import { useState } from "react";
import {
  AlertTriangle,
  ArrowRight,
  CheckCircle2,
  Clock,
  Flag,
  FolderGit2,
  GitBranch,
  MessageSquare,
  MoveRight,
  Plus,
  Scissors,
  Target,
  TrendingUp,
  X,
} from "lucide-react";
import { useBackHandler } from "../lib/backStack";
import { formatDurationMs } from "../lib/workflow";
import { ApiHttpError, type EstadoTransport } from "../transport/types";
import type {
  AgentRosterEntry,
  BurnupSeries,
  Epic,
  Milestone,
  Principal,
  ProjectOverviewResponse,
} from "../types/estado";
import { EntityChatPanel } from "./EntityChatPanel";
import { MarkdownText } from "./MarkdownText";

interface OverviewViewProps {
  transport: EstadoTransport;
  overview: ProjectOverviewResponse;
  currentPrincipal: Principal;
  agents: AgentRosterEntry[];
  liveTick?: number;
  onRefresh: () => Promise<void>;
  onOpenTask: (taskId: string) => void;
}

function BurnupSparkline({ burnup }: { burnup: BurnupSeries }) {
  const pts = burnup.points;
  const width = 220;
  const height = 56;
  const padX = 4;
  const padY = 6;

  if (pts.length === 0) {
    return (
      <div className="flex h-14 w-[220px] items-center justify-center rounded border border-zinc-800/80 bg-zinc-950/60 text-[11px] text-zinc-600">
        No burnup ledger yet
      </div>
    );
  }

  const maxY = Math.max(
    1,
    ...pts.map((p) => Math.max(p.total_scope_weight, p.done_weight)),
  );
  const xAt = (i: number) =>
    pts.length === 1
      ? width / 2
      : padX + (i / (pts.length - 1)) * (width - padX * 2);
  const yAt = (v: number) =>
    height - padY - (v / maxY) * (height - padY * 2);

  const scopePath = pts
    .map((p, i) => `${i === 0 ? "M" : "L"}${xAt(i).toFixed(1)},${yAt(p.total_scope_weight).toFixed(1)}`)
    .join(" ");
  const donePath = pts
    .map((p, i) => `${i === 0 ? "M" : "L"}${xAt(i).toFixed(1)},${yAt(p.done_weight).toFixed(1)}`)
    .join(" ");
  const areaPath = `${donePath} L${xAt(pts.length - 1).toFixed(1)},${(height - padY).toFixed(1)} L${xAt(0).toFixed(1)},${(height - padY).toFixed(1)} Z`;

  return (
    <svg
      width={width}
      height={height}
      viewBox={`0 0 ${width} ${height}`}
      className="overflow-visible"
      role="img"
      aria-label="Scope vs Completed burnup sparkline"
    >
      <defs>
        <linearGradient id="estadoBurnupFill" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0%" stopColor="#10b981" stopOpacity="0.28" />
          <stop offset="100%" stopColor="#10b981" stopOpacity="0.02" />
        </linearGradient>
      </defs>
      <path d={areaPath} fill="url(#estadoBurnupFill)" />
      <path
        d={scopePath}
        fill="none"
        stroke="#71717a"
        strokeWidth="1.5"
        strokeDasharray="3 3"
      />
      <path
        d={donePath}
        fill="none"
        stroke="#34d399"
        strokeWidth="2"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <circle
        cx={xAt(pts.length - 1)}
        cy={yAt(pts[pts.length - 1].done_weight)}
        r="2.8"
        fill="#34d399"
      />
    </svg>
  );
}

export function OverviewView({
  transport,
  overview,
  currentPrincipal,
  agents,
  liveTick = 0,
  onRefresh,
  onOpenTask,
}: OverviewViewProps) {
  const { project, milestones, epics, tasks, metrics } = overview;

  // Inline Epic chat toggles
  const [openEpicChatIds, setOpenEpicChatIds] = useState<
    Record<string, boolean>
  >({});

  // Parent Closing Guard confirmation modal
  const [closingGuard, setClosingGuard] = useState<{
    kind: "milestone" | "epic";
    id: string;
    label: string;
    message: string;
  } | null>(null);

  // Epic Move / Split modal
  const [epicAction, setEpicAction] = useState<{
    mode: "move" | "split";
    epic: Epic;
  } | null>(null);
  const [moveTargetMsId, setMoveTargetMsId] = useState<string>("");
  const [splitTitle, setSplitTitle] = useState("");
  const [splitOutcome, setSplitOutcome] = useState("");
  const [splitTaskIds, setSplitTaskIds] = useState<string[]>([]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Create Milestone / Create Epic modals
  const [showNewMilestone, setShowNewMilestone] = useState(false);
  const [msTitle, setMsTitle] = useState("");
  const [msSlug, setMsSlug] = useState("");
  const [msSlugEdited, setMsSlugEdited] = useState(false);
  const [msTargetDate, setMsTargetDate] = useState("");

  const [showNewEpic, setShowNewEpic] = useState(false);
  const [epTitle, setEpTitle] = useState("");
  const [epOutcome, setEpOutcome] = useState("");
  const [epMilestoneId, setEpMilestoneId] = useState("");
  const [epPriority, setEpPriority] = useState(2);

  const hasOpenEpicChat = Object.values(openEpicChatIds).some(Boolean);
  useBackHandler(hasOpenEpicChat, () => setOpenEpicChatIds({}));
  useBackHandler(showNewMilestone, () => setShowNewMilestone(false));
  useBackHandler(showNewEpic, () => setShowNewEpic(false));
  useBackHandler(Boolean(closingGuard), () => setClosingGuard(null));
  useBackHandler(Boolean(epicAction), () => setEpicAction(null));

  const slugify = (val: string) =>
    val
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 48);

  const openNewMilestone = () => {
    setMsTitle("");
    setMsSlug("");
    setMsSlugEdited(false);
    setMsTargetDate("");
    setShowNewMilestone(true);
  };

  const openNewEpic = (defaultMilestoneId = "") => {
    setEpTitle("");
    setEpOutcome("");
    setEpMilestoneId(defaultMilestoneId || milestones[0]?.id || "");
    setEpPriority(2);
    setShowNewEpic(true);
  };

  const handleCreateMilestone = async (e: React.FormEvent) => {
    e.preventDefault();
    const title = msTitle.trim();
    if (!title) return;
    setBusy(true);
    setError(null);
    try {
      const slug = (msSlug.trim() || slugify(title) || `ms-${Date.now()}`);
      await transport.createMilestone(project.id, {
        slug,
        title,
        target_date: msTargetDate.trim() || null,
      });
      setShowNewMilestone(false);
      await onRefresh();
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to create milestone",
      );
    } finally {
      setBusy(false);
    }
  };

  const handleCreateEpic = async (e: React.FormEvent) => {
    e.preventDefault();
    const title = epTitle.trim();
    if (!title) return;
    setBusy(true);
    setError(null);
    try {
      await transport.createEpic(project.id, {
        title,
        outcome: epOutcome.trim(),
        milestone_id: epMilestoneId || null,
        priority: epPriority,
      });
      setShowNewEpic(false);
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to create epic");
    } finally {
      setBusy(false);
    }
  };

  const taskById = new Map(tasks.map((t) => [t.id, t]));
  const epicRollupById = new Map(
    metrics.epic_rollups.map((r) => [r.epic_id, r]),
  );
  const msRollupById = new Map(
    metrics.milestone_rollups.map((r) => [r.milestone_id, r]),
  );

  const handleCompleteMilestone = async (ms: Milestone, force = false) => {
    setBusy(true);
    setError(null);
    try {
      await transport.completeMilestone(project.id, ms.id, force);
      setClosingGuard(null);
      await onRefresh();
    } catch (err) {
      if (err instanceof ApiHttpError && err.status === 409 && !force) {
        setClosingGuard({
          kind: "milestone",
          id: ms.id,
          label: `MS${ms.num} · ${ms.title}`,
          message: err.message,
        });
      } else {
        setError(err instanceof Error ? err.message : "Could not close milestone");
      }
    } finally {
      setBusy(false);
    }
  };

  const handleCompleteEpic = async (epic: Epic, force = false) => {
    setBusy(true);
    setError(null);
    try {
      await transport.completeEpic(project.id, epic.id, force);
      setClosingGuard(null);
      await onRefresh();
    } catch (err) {
      if (err instanceof ApiHttpError && err.status === 409 && !force) {
        setClosingGuard({
          kind: "epic",
          id: epic.id,
          label: `E${epic.num} · ${epic.title}`,
          message: err.message,
        });
      } else {
        setError(err instanceof Error ? err.message : "Could not close epic");
      }
    } finally {
      setBusy(false);
    }
  };

  const openMoveModal = (epic: Epic) => {
    setMoveTargetMsId(epic.milestone_id ?? "");
    setEpicAction({ mode: "move", epic });
  };

  const openSplitModal = (epic: Epic) => {
    setSplitTitle(`${epic.title} (Part 2)`);
    setSplitOutcome("");
    setSplitTaskIds([]);
    setEpicAction({ mode: "split", epic });
  };

  const submitEpicAction = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!epicAction) return;
    setBusy(true);
    setError(null);
    try {
      if (epicAction.mode === "move") {
        await transport.moveEpic(
          project.id,
          epicAction.epic.id,
          moveTargetMsId || null,
        );
      } else {
        const created = await transport.createEpic(project.id, {
          milestone_id: epicAction.epic.milestone_id,
          title: splitTitle.trim(),
          outcome: splitOutcome.trim(),
          priority: epicAction.epic.priority,
        });
        for (const tid of splitTaskIds) {
          await transport.updateTask(project.id, tid, { epic_id: created.id });
        }
      }
      setEpicAction(null);
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Epic update failed");
    } finally {
      setBusy(false);
    }
  };

  const eta = metrics.eta_summary;

  const unassignedEpics = epics.filter((e) => !e.milestone_id);

  return (
    <div className="w-full space-y-5 p-5">
      {/* Overview Top Toolbar */}
      <div className="flex flex-wrap items-center justify-between gap-3 border-b border-zinc-800/80 pb-3">
        <div className="min-w-0">
          <div className="flex flex-wrap items-center gap-2">
            <h1 className="text-sm font-medium text-zinc-100">
              {project.name} — Overview
            </h1>
            {project.root_path && (
              <span
                title={`Attached local folder: ${project.root_path}`}
                className="inline-flex max-w-full items-center gap-1.5 rounded border border-zinc-800 bg-zinc-900/80 px-2 py-0.5 font-mono text-[10px] text-zinc-300"
              >
                <FolderGit2 className="h-3 w-3 shrink-0 text-emerald-400" />
                <span className="truncate">{project.root_path}</span>
              </span>
            )}
          </div>
          <p className="mt-0.5 text-xs text-zinc-500">
            Milestones, outcome-driven epics, deterministic pace, and burnup
            ledger.
          </p>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            onClick={openNewMilestone}
            className="inline-flex items-center gap-1.5 rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-xs font-medium text-zinc-200 transition hover:border-zinc-600 hover:bg-zinc-800"
          >
            <Plus className="h-3.5 w-3.5 text-indigo-400" />
            New Milestone
          </button>
          <button
            type="button"
            onClick={() => openNewEpic()}
            className="inline-flex items-center gap-1.5 rounded-md bg-zinc-100 px-2.5 py-1.5 text-xs font-medium text-zinc-950 transition hover:bg-white"
          >
            <Plus className="h-3.5 w-3.5" />
            New Epic
          </button>
        </div>
      </div>

      {error && (
        <div className="flex items-center gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
          <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
          {error}
        </div>
      )}

      {/* DETERMINISTIC PACE & BURNUP STRIP (78.6) */}
      <section className="grid gap-3 md:grid-cols-3">
        {/* 1. ETA Band (Timekeeper) */}
        <div className="rounded-lg border border-zinc-800/90 bg-zinc-900/40 p-4">
          <div className="flex items-center justify-between text-[11px] text-zinc-400">
            <span className="flex items-center gap-1.5 font-medium text-zinc-300">
              <Clock className="h-3.5 w-3.5 text-indigo-400" />
              Deterministic Pace
            </span>
            <span className="font-mono text-[10px] text-zinc-500">
              0 LLM tokens
            </span>
          </div>

          <div className="mt-2.5">
            {eta.kind === "complete" && (
              <div className="text-base font-semibold text-emerald-400">
                Complete
              </div>
            )}
            {eta.kind === "calibrating" && (
              <div>
                <div className="text-base font-semibold text-zinc-200">
                  Calibrating
                </div>
                <div className="mt-0.5 text-[11px] text-zinc-500 tabular-nums">
                  {eta.samples}/{eta.min_required} completed leaf samples needed
                </div>
              </div>
            )}
            {eta.kind === "estimate" && (
              <div>
                <div className="font-mono text-base font-semibold text-zinc-100 tabular-nums">
                  {formatDurationMs(eta.p50_ms)} – {formatDurationMs(eta.p85_ms)}
                </div>
                <div className="mt-0.5 text-[11px] text-zinc-400 tabular-nums">
                  p50–p85 remaining · {eta.active_workers} active worker
                  {eta.active_workers === 1 ? "" : "s"}
                </div>
              </div>
            )}
            {eta.kind === "blocked" && (
              <div>
                <div className="flex items-center gap-1.5 text-sm font-semibold text-rose-300">
                  <AlertTriangle className="h-4 w-4 shrink-0" />
                  Blocked on {eta.blocking_questions.join(", ")}
                </div>
                {eta.unblocked_p50_ms !== null && eta.unblocked_p85_ms !== null && (
                  <div className="mt-1 font-mono text-[11px] text-zinc-400 tabular-nums">
                    Once unblocked: {formatDurationMs(eta.unblocked_p50_ms)} –{" "}
                    {formatDurationMs(eta.unblocked_p85_ms)}
                  </div>
                )}
              </div>
            )}
          </div>
        </div>

        {/* 2. SVG Burnup Sparkline + Scope-Creep Pill */}
        <div className="rounded-lg border border-zinc-800/90 bg-zinc-900/40 p-4">
          <div className="flex items-center justify-between gap-2 text-[11px]">
            <span className="flex items-center gap-1.5 font-medium text-zinc-300">
              <TrendingUp className="h-3.5 w-3.5 text-emerald-400" />
              Burnup
            </span>
            <div className="flex items-center gap-1.5">
              <span className="font-mono text-[11px] text-zinc-300 tabular-nums">
                {metrics.burnup.done_weight}/{metrics.burnup.total_weight} pts
              </span>
              {metrics.burnup.scope_added_weight > 0 && (
                <span className="rounded border border-amber-500/30 bg-amber-500/10 px-1.5 py-0.5 font-mono text-[10px] text-amber-300 tabular-nums">
                  +{metrics.burnup.scope_added_weight} pts added
                </span>
              )}
            </div>
          </div>
          <div className="mt-2 flex items-center justify-center">
            <BurnupSparkline burnup={metrics.burnup} />
          </div>
        </div>

        {/* 3. Next Deliverable */}
        <div className="rounded-lg border border-zinc-800/90 bg-zinc-900/40 p-4">
          <div className="flex items-center justify-between text-[11px] text-zinc-400">
            <span className="flex items-center gap-1.5 font-medium text-zinc-300">
              <Target className="h-3.5 w-3.5 text-emerald-400" />
              Next Deliverable
            </span>
            {metrics.next_deliverable && (
              <span className="font-mono text-[11px] text-emerald-300 tabular-nums">
                {metrics.next_deliverable.pct}%
              </span>
            )}
          </div>
          {metrics.next_deliverable ? (
            <div className="mt-2 space-y-1">
              <div className="flex items-center gap-1.5 text-xs font-medium text-zinc-100">
                <span className="font-mono text-zinc-400">
                  {metrics.next_deliverable.code}
                </span>
                <span className="truncate">{metrics.next_deliverable.title}</span>
              </div>
              {metrics.next_deliverable.outcome && (
                <p className="line-clamp-2 text-[11px] text-zinc-400">
                  {metrics.next_deliverable.outcome}
                </p>
              )}
              <div className="pt-1 font-mono text-[10px] text-zinc-500 tabular-nums">
                {metrics.next_deliverable.remaining_tasks} task
                {metrics.next_deliverable.remaining_tasks === 1 ? "" : "s"} ·{" "}
                {metrics.next_deliverable.remaining_weight} pts remaining
              </div>
            </div>
          ) : (
            <div className="mt-3 text-xs text-zinc-500">
              No open epics remaining.
            </div>
          )}
        </div>
      </section>

      {/* CRITICAL PATH HIGHLIGHT */}
      {metrics.critical_path.chain.length > 0 && (
        <section className="flex flex-wrap items-center gap-2 rounded-lg border border-zinc-800/80 bg-zinc-900/30 px-3.5 py-2.5 text-xs">
          <span className="flex items-center gap-1.5 text-[11px] font-medium text-zinc-400">
            <GitBranch className="h-3.5 w-3.5 text-amber-400" />
            Critical Path
          </span>
          <div className="flex flex-wrap items-center gap-1.5">
            {metrics.critical_path.chain.map((tid, idx) => {
              const t = taskById.get(tid);
              const isHead = tid === metrics.critical_path.bottleneck_head;
              return (
                <span key={tid} className="inline-flex items-center gap-1.5">
                  {idx > 0 && (
                    <ArrowRight className="h-3 w-3 text-zinc-600" />
                  )}
                  <button
                    type="button"
                    onClick={() => onOpenTask(tid)}
                    className={`inline-flex items-center gap-1 rounded border px-2 py-0.5 text-[11px] transition ${
                      isHead
                        ? "border-amber-500/40 bg-amber-500/10 text-amber-200 hover:bg-amber-500/20"
                        : "border-zinc-800 bg-zinc-950 text-zinc-300 hover:border-zinc-700"
                    }`}
                  >
                    <span className="font-mono">
                      #{t?.code ?? tid.slice(0, 6)}
                    </span>
                    {t && (
                      <span className="max-w-[160px] truncate">{t.title}</span>
                    )}
                    {isHead && (
                      <span className="ml-0.5 rounded bg-amber-500/20 px-1 text-[9px] uppercase tracking-wide text-amber-300">
                        bottleneck
                      </span>
                    )}
                  </button>
                </span>
              );
            })}
          </div>
        </section>
      )}

      {/* MILESTONES -> EPICS HIERARCHY */}
      <section className="space-y-4">
        <div className="flex items-center justify-between">
          <h2 className="text-xs font-medium uppercase tracking-wider text-zinc-400">
            Milestones &amp; Epics
          </h2>
          <span className="text-[11px] text-zinc-500">
            Open parents clamp strictly to ≤ 99% until explicitly closed
          </span>
        </div>

        {milestones.length === 0 && unassignedEpics.length === 0 && (
          <div className="rounded-lg border border-dashed border-zinc-800 bg-zinc-900/20 px-6 py-10 text-center">
            <div className="text-sm font-medium text-zinc-200">
              No milestones or epics yet
            </div>
            <p className="mt-1 text-xs text-zinc-500">
              Structure your project with a target milestone or create your
              first outcome-driven epic.
            </p>
            <div className="mt-4 flex flex-wrap items-center justify-center gap-2">
              <button
                type="button"
                onClick={openNewMilestone}
                className="inline-flex items-center gap-1.5 rounded-md border border-zinc-700 bg-zinc-900 px-3 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-800"
              >
                <Plus className="h-3.5 w-3.5 text-indigo-400" />
                New Milestone
              </button>
              <button
                type="button"
                onClick={() => openNewEpic()}
                className="inline-flex items-center gap-1.5 rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white"
              >
                <Plus className="h-3.5 w-3.5" />
                New Epic
              </button>
            </div>
          </div>
        )}

        {milestones.map((ms) => {
          const mr = msRollupById.get(ms.id);
          const pct = mr?.pct ?? (ms.status === "done" ? 100 : 0);
          const msEpics = epics.filter((e) => e.milestone_id === ms.id);

          return (
            <div
              key={ms.id}
              className="overflow-hidden rounded-lg border border-zinc-800/90 bg-zinc-900/25"
            >
              {/* Milestone Header */}
              <div className="flex flex-wrap items-center justify-between gap-3 border-b border-zinc-800/80 bg-zinc-900/60 px-4 py-3">
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <Flag className="h-3.5 w-3.5 text-indigo-400" />
                    <span className="font-mono text-xs text-zinc-400">
                      MS{ms.num}
                    </span>
                    <h3 className="text-xs font-semibold text-zinc-100">
                      {ms.title}
                    </h3>
                    {ms.target_date && (
                      <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                        target {ms.target_date}
                      </span>
                    )}
                    {mr?.ready_to_close && (
                      <span className="rounded-full border border-emerald-500/40 bg-emerald-500/15 px-2 py-0.5 text-[10px] font-medium text-emerald-300">
                        Ready to close
                      </span>
                    )}
                    {ms.status === "done" && (
                      <span className="rounded-full border border-emerald-500/30 bg-emerald-500/10 px-2 py-0.5 text-[10px] text-emerald-300">
                        Done 100%
                      </span>
                    )}
                  </div>
                </div>

                <div className="flex items-center gap-3">
                  <div className="flex items-center gap-2">
                    <div className="h-1.5 w-24 overflow-hidden rounded-full bg-zinc-800">
                      <div
                        className={`h-full transition-all ${
                          pct === 100 ? "bg-emerald-400" : "bg-indigo-400"
                        }`}
                        style={{ width: `${pct}%` }}
                      />
                    </div>
                    <span className="font-mono text-xs text-zinc-200 tabular-nums">
                      {pct}%
                    </span>
                    {mr && (
                      <span className="font-mono text-[11px] text-zinc-500 tabular-nums">
                        {mr.done_tasks}/{mr.total_tasks}
                      </span>
                    )}
                  </div>
                  {ms.status !== "done" && (
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleCompleteMilestone(ms, false)}
                      className="inline-flex items-center gap-1 rounded-md border border-zinc-700 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:border-emerald-500/40 hover:text-emerald-300"
                    >
                      <CheckCircle2 className="h-3 w-3" />
                      Close MS
                    </button>
                  )}
                </div>
              </div>

              {/* Epics inside Milestone */}
              <div className="divide-y divide-zinc-800/70">
                {msEpics.length === 0 ? (
                  <div className="flex items-center justify-between gap-2 px-4 py-3 text-xs text-zinc-500">
                    <span>No epics assigned to this milestone yet.</span>
                    <button
                      type="button"
                      onClick={() => openNewEpic(ms.id)}
                      className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700 hover:text-zinc-100"
                    >
                      <Plus className="h-3 w-3" />
                      Add Epic
                    </button>
                  </div>
                ) : (
                  msEpics.map((epic) => {
                    const er = epicRollupById.get(epic.id);
                    const epPct =
                      er?.pct ?? (epic.status === "done" ? 100 : 0);

                    const chatOpen = Boolean(openEpicChatIds[epic.id]);

                    return (
                      <div key={epic.id} className="transition hover:bg-zinc-900/30">
                        <div className="flex flex-wrap items-center justify-between gap-3 px-4 py-3">
                          <div className="min-w-0 flex-1 space-y-0.5">
                            <div className="flex flex-wrap items-center gap-2">
                              <FolderGit2 className="h-3.5 w-3.5 text-zinc-500" />
                              <span className="font-mono text-[11px] text-zinc-400">
                                E{epic.num}
                              </span>
                              <span className="text-xs font-medium text-zinc-100">
                                {epic.title}
                              </span>
                              {er?.ready_to_close && (
                                <span className="rounded-full border border-emerald-500/40 bg-emerald-500/15 px-2 py-0.5 text-[10px] font-medium text-emerald-300">
                                  Ready to close
                                </span>
                              )}
                              {(er?.stalled ?? 0) > 0 && (
                                <span className="rounded border border-rose-500/30 bg-rose-500/10 px-1.5 py-0.5 text-[10px] text-rose-300 tabular-nums">
                                  {er?.stalled} stalled
                                </span>
                              )}
                              {(er?.in_review ?? 0) > 0 && (
                                <span className="rounded border border-violet-500/30 bg-violet-500/10 px-1.5 py-0.5 text-[10px] text-violet-300 tabular-nums">
                                  {er?.in_review} in review
                                </span>
                              )}
                            </div>
                            {epic.outcome && (
                              <MarkdownText
                                text={epic.outcome}
                                compact
                                className="pl-5 text-zinc-400"
                              />
                            )}
                          </div>

                          <div className="flex items-center gap-3">
                            <div className="flex items-center gap-2">
                              <div className="h-1.5 w-20 overflow-hidden rounded-full bg-zinc-800">
                                <div
                                  className={`h-full ${
                                    epPct === 100
                                      ? "bg-emerald-400"
                                      : "bg-sky-400"
                                  }`}
                                  style={{ width: `${epPct}%` }}
                                />
                              </div>
                              <span className="w-8 text-right font-mono text-[11px] text-zinc-300 tabular-nums">
                                {epPct}%
                              </span>
                              {er && (
                                <span className="font-mono text-[11px] text-zinc-500 tabular-nums">
                                  {er.done_tasks}/{er.total_tasks}
                                </span>
                              )}
                            </div>

                            <div className="flex items-center gap-1">
                              <button
                                type="button"
                                title={`Discuss E${epic.num}`}
                                onClick={() =>
                                  setOpenEpicChatIds((prev) => ({
                                    ...prev,
                                    [epic.id]: !prev[epic.id],
                                  }))
                                }
                                className={`inline-flex items-center gap-1 rounded border px-2 py-1 text-[11px] transition ${
                                  chatOpen
                                    ? "border-indigo-500/40 bg-indigo-500/15 text-indigo-200"
                                    : "border-zinc-800 text-zinc-400 hover:border-zinc-700 hover:bg-zinc-900 hover:text-zinc-200"
                                }`}
                              >
                                <MessageSquare className="h-3 w-3" />
                                Chat
                              </button>
                              <button
                                type="button"
                                title="Move epic to another milestone"
                                onClick={() => openMoveModal(epic)}
                                className="rounded border border-zinc-800 p-1 text-zinc-400 hover:border-zinc-700 hover:bg-zinc-900 hover:text-zinc-200"
                              >
                                <MoveRight className="h-3.5 w-3.5" />
                              </button>
                              <button
                                type="button"
                                title="Split tasks into new epic"
                                onClick={() => openSplitModal(epic)}
                                className="rounded border border-zinc-800 p-1 text-zinc-400 hover:border-zinc-700 hover:bg-zinc-900 hover:text-zinc-200"
                              >
                                <Scissors className="h-3.5 w-3.5" />
                              </button>
                              {epic.status !== "done" && (
                                <button
                                  type="button"
                                  title="Close epic"
                                  disabled={busy}
                                  onClick={() =>
                                    void handleCompleteEpic(epic, false)
                                  }
                                  className="rounded border border-zinc-800 px-2 py-1 text-[11px] text-zinc-400 hover:border-emerald-500/40 hover:text-emerald-300"
                                >
                                  Close
                                </button>
                              )}
                            </div>
                          </div>
                        </div>
                        {chatOpen && (
                          <div className="px-4 pb-3">
                            <EntityChatPanel
                              transport={transport}
                              projectId={project.id}
                              entityKind="epic"
                              entityId={epic.id}
                              entityLabel={`E${epic.num}`}
                              currentPrincipal={currentPrincipal}
                              agents={agents}
                              liveTick={liveTick}
                              compact
                              onMessageSent={() => void onRefresh()}
                            />
                          </div>
                        )}
                      </div>
                    );
                  })
                )}
              </div>
            </div>
          );
        })}

        {unassignedEpics.length > 0 && (
          <div className="overflow-hidden rounded-lg border border-zinc-800/70 bg-zinc-950/60">
            <div className="border-b border-zinc-800/70 px-4 py-2 text-xs text-zinc-400">
              Backlog Epics (No Milestone)
            </div>
            <div className="divide-y divide-zinc-900">
              {unassignedEpics.map((epic) => {
                const chatOpen = Boolean(openEpicChatIds[epic.id]);
                return (
                  <div key={epic.id}>
                    <div className="flex items-center justify-between gap-2 px-4 py-2.5 text-xs">
                      <div className="min-w-0">
                        <span className="mr-2 font-mono text-zinc-500">
                          E{epic.num}
                        </span>
                        <span className="text-zinc-200">{epic.title}</span>
                      </div>
                      <div className="flex shrink-0 items-center gap-1.5">
                        <button
                          type="button"
                          onClick={() =>
                            setOpenEpicChatIds((prev) => ({
                              ...prev,
                              [epic.id]: !prev[epic.id],
                            }))
                          }
                          className={`inline-flex items-center gap-1 rounded border px-2 py-1 text-[11px] transition ${
                            chatOpen
                              ? "border-indigo-500/40 bg-indigo-500/15 text-indigo-200"
                              : "border-zinc-800 text-zinc-400 hover:text-zinc-200"
                          }`}
                        >
                          <MessageSquare className="h-3 w-3" />
                          Chat
                        </button>
                        <button
                          type="button"
                          onClick={() => openMoveModal(epic)}
                          className="rounded border border-zinc-800 px-2 py-1 text-[11px] text-zinc-400 hover:text-zinc-200"
                        >
                          Assign Milestone
                        </button>
                      </div>
                    </div>
                    {chatOpen && (
                      <div className="px-4 pb-3">
                        <EntityChatPanel
                          transport={transport}
                          projectId={project.id}
                          entityKind="epic"
                          entityId={epic.id}
                          entityLabel={`E${epic.num}`}
                          currentPrincipal={currentPrincipal}
                          agents={agents}
                          liveTick={liveTick}
                          compact
                          onMessageSent={() => void onRefresh()}
                        />
                      </div>
                    )}
                  </div>
                );
              })}
            </div>
          </div>
        )}

        {(() => {
          const ungrouped = tasks.filter(
            (t) =>
              t.parent_task_id === null &&
              t.epic_id === null &&
              t.deleted_at_ms === null,
          );
          if (ungrouped.length === 0) return null;
          const rollupByTaskId = new Map(
            metrics.task_rollups.map((r) => [r.task_id, r]),
          );
          return (
            <div className="overflow-hidden rounded-lg border border-zinc-800/70 bg-zinc-950/60">
              <div className="flex items-center justify-between border-b border-zinc-800/70 px-4 py-2 text-xs text-zinc-400">
                <span>Ungrouped Tasks (No Epic)</span>
                <span className="font-mono text-[10px] text-zinc-500">
                  {ungrouped.length} top-level
                </span>
              </div>
              <div className="divide-y divide-zinc-900">
                {ungrouped.map((t) => {
                  const r = rollupByTaskId.get(t.id);
                  const pct = r?.pct ?? t.pct;
                  return (
                    <button
                      key={t.id}
                      type="button"
                      onClick={() => onOpenTask(t.id)}
                      className="flex w-full items-center justify-between gap-3 px-4 py-2.5 text-left text-xs transition hover:bg-zinc-900/50"
                    >
                      <div className="min-w-0 flex-1 truncate">
                        <span className="mr-2 font-mono text-zinc-500">
                          #{t.code}
                        </span>
                        <span className="text-zinc-200">{t.title}</span>
                      </div>
                      <div className="flex shrink-0 items-center gap-2.5 font-mono text-[11px] tabular-nums">
                        {r && r.total_subtasks > 0 && (
                          <span className="text-zinc-500">
                            {r.done_subtasks}/{r.total_subtasks} sub
                          </span>
                        )}
                        <span
                          className={
                            pct === 100
                              ? "text-emerald-400"
                              : pct > 0
                                ? "text-sky-300"
                                : "text-zinc-500"
                          }
                        >
                          {pct}%
                        </span>
                      </div>
                    </button>
                  );
                })}
              </div>
            </div>
          );
        })()}
      </section>

      {/* CREATE MILESTONE MODAL */}
      {showNewMilestone && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 px-4 backdrop-blur-xs">
          <div className="w-full max-w-md rounded-xl border border-zinc-800 bg-zinc-950 p-5 shadow-2xl">
            <div className="mb-3 flex items-center justify-between">
              <span className="flex items-center gap-2 text-sm font-medium text-zinc-100">
                <Flag className="h-4 w-4 text-indigo-400" />
                New Milestone
              </span>
              <button
                type="button"
                onClick={() => setShowNewMilestone(false)}
                className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <form onSubmit={handleCreateMilestone} className="space-y-3">
              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">Title</label>
                <input
                  type="text"
                  required
                  autoFocus
                  value={msTitle}
                  onChange={(e) => {
                    const next = e.target.value;
                    setMsTitle(next);
                    if (!msSlugEdited) setMsSlug(slugify(next));
                  }}
                  placeholder="e.g. v2 Alpha — Launch Readiness"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>
              <div className="grid grid-cols-2 gap-2.5">
                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">Slug</label>
                  <input
                    type="text"
                    required
                    value={msSlug}
                    onChange={(e) => {
                      setMsSlugEdited(true);
                      setMsSlug(e.target.value);
                    }}
                    placeholder="v2-alpha"
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                  />
                </div>
                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">
                    Target Date (optional)
                  </label>
                  <input
                    type="date"
                    value={msTargetDate}
                    onChange={(e) => setMsTargetDate(e.target.value)}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 font-mono text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  />
                </div>
              </div>
              <div className="flex justify-end gap-2 pt-1">
                <button
                  type="button"
                  onClick={() => setShowNewMilestone(false)}
                  className="rounded-lg border border-zinc-800 px-3 py-1.5 text-xs text-zinc-400 hover:text-zinc-200"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={busy || !msTitle.trim()}
                  className="rounded-lg bg-zinc-100 px-3.5 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white disabled:opacity-50"
                >
                  {busy ? "Creating..." : "Create Milestone"}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {/* CREATE EPIC MODAL */}
      {showNewEpic && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 px-4 backdrop-blur-xs">
          <div className="w-full max-w-md rounded-xl border border-zinc-800 bg-zinc-950 p-5 shadow-2xl">
            <div className="mb-3 flex items-center justify-between">
              <span className="flex items-center gap-2 text-sm font-medium text-zinc-100">
                <FolderGit2 className="h-4 w-4 text-emerald-400" />
                New Epic
              </span>
              <button
                type="button"
                onClick={() => setShowNewEpic(false)}
                className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>
            <form onSubmit={handleCreateEpic} className="space-y-3">
              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">Title</label>
                <input
                  type="text"
                  required
                  autoFocus
                  value={epTitle}
                  onChange={(e) => setEpTitle(e.target.value)}
                  placeholder="e.g. Native-Wake Runner & Worktrees"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>
              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  Outcome (what this enables)
                </label>
                <input
                  type="text"
                  value={epOutcome}
                  onChange={(e) => setEpOutcome(e.target.value)}
                  placeholder="Clear deliverable outcome for users or agents..."
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>
              <div className="grid grid-cols-2 gap-2.5">
                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">Milestone</label>
                  <select
                    value={epMilestoneId}
                    onChange={(e) => setEpMilestoneId(e.target.value)}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value="">(Backlog — No Milestone)</option>
                    {milestones.map((m) => (
                      <option key={m.id} value={m.id}>
                        MS{m.num} · {m.title}
                      </option>
                    ))}
                  </select>
                </div>
                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">Priority</label>
                  <select
                    value={epPriority}
                    onChange={(e) => setEpPriority(Number(e.target.value))}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-2 font-mono text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value={0}>P0 — Critical</option>
                    <option value={1}>P1 — High</option>
                    <option value={2}>P2 — Normal</option>
                    <option value={3}>P3 — Low</option>
                  </select>
                </div>
              </div>
              <div className="flex justify-end gap-2 pt-1">
                <button
                  type="button"
                  onClick={() => setShowNewEpic(false)}
                  className="rounded-lg border border-zinc-800 px-3 py-1.5 text-xs text-zinc-400 hover:text-zinc-200"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={busy || !epTitle.trim()}
                  className="rounded-lg bg-zinc-100 px-3.5 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white disabled:opacity-50"
                >
                  {busy ? "Creating..." : "Create Epic"}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {/* PARENT CLOSING GUARD MODAL */}
      {closingGuard && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 px-4 backdrop-blur-xs">
          <div className="w-full max-w-md rounded-xl border border-amber-500/30 bg-zinc-950 p-5 shadow-2xl">
            <div className="flex items-center gap-2 text-sm font-medium text-amber-300">
              <AlertTriangle className="h-4 w-4" />
              Parent Closing Guard
            </div>
            <div className="mt-2 text-xs font-medium text-zinc-100">
              {closingGuard.label}
            </div>
            <p className="mt-1.5 text-xs text-zinc-400">
              {closingGuard.message}
            </p>
            <div className="mt-4 flex justify-end gap-2">
              <button
                type="button"
                onClick={() => setClosingGuard(null)}
                className="rounded-lg border border-zinc-800 px-3 py-1.5 text-xs text-zinc-300 hover:bg-zinc-900"
              >
                Keep Open (Safe)
              </button>
              <button
                type="button"
                disabled={busy}
                onClick={() => {
                  if (closingGuard.kind === "milestone") {
                    const ms = milestones.find((m) => m.id === closingGuard.id);
                    if (ms) void handleCompleteMilestone(ms, true);
                  } else {
                    const ep = epics.find((e) => e.id === closingGuard.id);
                    if (ep) void handleCompleteEpic(ep, true);
                  }
                }}
                className="rounded-lg bg-amber-500 px-3 py-1.5 text-xs font-medium text-zinc-950 hover:bg-amber-400"
              >
                Force Close Anyway
              </button>
            </div>
          </div>
        </div>
      )}

      {/* EPIC MOVE / SPLIT MODAL */}
      {epicAction && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 px-4 backdrop-blur-xs">
          <div className="w-full max-w-md rounded-xl border border-zinc-800 bg-zinc-950 p-5 shadow-2xl">
            <div className="mb-3 flex items-center justify-between">
              <span className="text-sm font-medium text-zinc-100">
                {epicAction.mode === "move"
                  ? `Move E${epicAction.epic.num} to Milestone`
                  : `Split Tasks from E${epicAction.epic.num}`}
              </span>
              <button
                type="button"
                onClick={() => setEpicAction(null)}
                className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <form onSubmit={submitEpicAction} className="space-y-3">
              {epicAction.mode === "move" ? (
                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">
                    Target Milestone
                  </label>
                  <select
                    value={moveTargetMsId}
                    onChange={(e) => setMoveTargetMsId(e.target.value)}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value="">(Unassigned Backlog)</option>
                    {milestones.map((m) => (
                      <option key={m.id} value={m.id}>
                        MS{m.num} · {m.title}
                      </option>
                    ))}
                  </select>
                </div>
              ) : (
                <>
                  <div className="space-y-1">
                    <label className="text-[11px] text-zinc-400">
                      New Epic Title
                    </label>
                    <input
                      type="text"
                      required
                      value={splitTitle}
                      onChange={(e) => setSplitTitle(e.target.value)}
                      className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                    />
                  </div>
                  <div className="space-y-1">
                    <label className="text-[11px] text-zinc-400">
                      Outcome (what this enables)
                    </label>
                    <input
                      type="text"
                      value={splitOutcome}
                      onChange={(e) => setSplitOutcome(e.target.value)}
                      placeholder="Clear deliverable outcome..."
                      className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                    />
                  </div>
                  <div className="space-y-1">
                    <label className="text-[11px] text-zinc-400">
                      Select tasks to move into new epic
                    </label>
                    <div className="max-h-40 space-y-1 overflow-y-auto rounded-lg border border-zinc-800 bg-zinc-900/50 p-2">
                      {tasks
                        .filter(
                          (t) =>
                            t.epic_id === epicAction.epic.id &&
                            t.parent_task_id === null,
                        )
                        .map((t) => {
                          const checked = splitTaskIds.includes(t.id);
                          return (
                            <label
                              key={t.id}
                              className="flex cursor-pointer items-center gap-2 rounded px-1.5 py-1 text-xs text-zinc-200 hover:bg-zinc-800/60"
                            >
                              <input
                                type="checkbox"
                                checked={checked}
                                onChange={() =>
                                  setSplitTaskIds((prev) =>
                                    checked
                                      ? prev.filter((id) => id !== t.id)
                                      : [...prev, t.id],
                                  )
                                }
                              />
                              <span className="font-mono text-zinc-500">
                                #{t.code}
                              </span>
                              <span className="truncate">{t.title}</span>
                            </label>
                          );
                        })}
                    </div>
                  </div>
                </>
              )}

              <div className="flex justify-end gap-2 pt-1">
                <button
                  type="button"
                  onClick={() => setEpicAction(null)}
                  className="rounded-lg border border-zinc-800 px-3 py-1.5 text-xs text-zinc-400 hover:text-zinc-200"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={busy}
                  className="rounded-lg bg-zinc-100 px-3.5 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white disabled:opacity-50"
                >
                  {epicAction.mode === "move" ? "Move Epic" : "Create & Split"}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}
    </div>
  );
}
