import { useCallback, useEffect, useMemo, useState } from "react";
import {
  AlertTriangle,
  ArrowRightLeft,
  CheckCircle2,
  Clock,
  Loader2,
  MessageSquare,
  Plus,
  Scale,
  X,
} from "lucide-react";
import { useBackHandler } from "../lib/backStack";
import { formatRelativeTime } from "../lib/workflow";
import type { EstadoTransport } from "../transport/types";
import type {
  AgentRosterEntry,
  Decision,
  DecisionStatus,
  Epic,
  Principal,
  Question,
  Task,
} from "../types/estado";
import { EntityChatPanel } from "./EntityChatPanel";
import { MarkdownText } from "./MarkdownText";

interface DecisionsViewProps {
  transport: EstadoTransport;
  projectId: string;
  currentPrincipal: Principal;
  agents: AgentRosterEntry[];
  epics: Epic[];
  tasks: Task[];
  questions: Question[];
  liveTick?: number;
  onRefreshProject: () => Promise<void>;
  onOpenTask?: (taskId: string) => void;
}

type StatusFilter = "all" | "active" | "proposed" | "superseded" | "rejected";

const STATUS_BADGE: Record<
  DecisionStatus,
  { label: string; cls: string }
> = {
  accepted: {
    label: "Active",
    cls: "border-emerald-500/35 bg-emerald-500/10 text-emerald-300",
  },
  proposed: {
    label: "Proposed",
    cls: "border-amber-500/35 bg-amber-500/10 text-amber-300",
  },
  superseded: {
    label: "Superseded",
    cls: "border-zinc-700 bg-zinc-900 text-zinc-400",
  },
  rejected: {
    label: "Rejected",
    cls: "border-rose-500/35 bg-rose-500/10 text-rose-300",
  },
};

export function DecisionsView({
  transport,
  projectId,
  currentPrincipal,
  agents,
  epics,
  tasks,
  questions,
  liveTick = 0,
  onRefreshProject,
  onOpenTask,
}: DecisionsViewProps) {
  const [decisions, setDecisions] = useState<Decision[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [statusFilter, setStatusFilter] = useState<StatusFilter>("all");
  const [query, setQuery] = useState("");
  const [openChatIds, setOpenChatIds] = useState<Record<string, boolean>>({});

  // Record Decision modal state
  const [showCreateModal, setShowCreateModal] = useState(false);
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [alternativesText, setAlternativesText] = useState("");
  const [status, setStatus] = useState<DecisionStatus>("accepted");
  const [linkedEpicId, setLinkedEpicId] = useState("");
  const [linkedTaskId, setLinkedTaskId] = useState("");
  const [linkedQuestionId, setLinkedQuestionId] = useState("");
  const [supersedeTargetId, setSupersedeTargetId] = useState<string | null>(
    null,
  );
  const [saving, setSaving] = useState(false);

  useBackHandler(showCreateModal, () => {
    if (!saving) setShowCreateModal(false);
  });

  const loadDecisions = useCallback(
    async (silent = false) => {
      if (!projectId) return;
      if (!silent) setLoading(true);
      setError(null);
      try {
        const list = await transport.listDecisions(projectId);
        setDecisions(list);
      } catch (err) {
        setError(
          err instanceof Error ? err.message : "Failed to load decisions",
        );
      } finally {
        setLoading(false);
      }
    },
    [transport, projectId],
  );

  useEffect(() => {
    void loadDecisions(false);
  }, [loadDecisions]);

  useEffect(() => {
    if (liveTick > 0) {
      void loadDecisions(true);
    }
  }, [liveTick, loadDecisions]);

  const principalLabelById = useMemo(() => {
    const map = new Map<string, string>();
    map.set(currentPrincipal.id, `@${currentPrincipal.handle}`);
    for (const a of agents) {
      map.set(a.principal_id, `@${a.handle}`);
    }
    return map;
  }, [agents, currentPrincipal]);

  const decisionById = useMemo(
    () => new Map(decisions.map((d) => [d.id, d])),
    [decisions],
  );
  const epicById = useMemo(() => new Map(epics.map((e) => [e.id, e])), [epics]);
  const taskById = useMemo(() => new Map(tasks.map((t) => [t.id, t])), [tasks]);
  const questionById = useMemo(
    () => new Map(questions.map((q) => [q.id, q])),
    [questions],
  );

  const filteredDecisions = useMemo(() => {
    const q = query.trim().toLowerCase();
    return decisions.filter((d) => {
      if (statusFilter === "active" && d.status !== "accepted") return false;
      if (
        statusFilter !== "all" &&
        statusFilter !== "active" &&
        d.status !== statusFilter
      ) {
        return false;
      }
      if (!q) return true;
      const hay = [
        `d${d.num}`,
        d.title,
        d.body,
        ...d.alternatives,
        d.status,
      ]
        .join(" ")
        .toLowerCase();
      return hay.includes(q);
    });
  }, [decisions, statusFilter, query]);

  const openCreateModal = (supersedingDecision?: Decision) => {
    setTitle("");
    setBody("");
    setAlternativesText("");
    setStatus("accepted");
    setLinkedEpicId(supersedingDecision?.epic_id ?? "");
    setLinkedTaskId(supersedingDecision?.task_id ?? "");
    setLinkedQuestionId(supersedingDecision?.question_id ?? "");
    setSupersedeTargetId(supersedingDecision?.id ?? null);
    setShowCreateModal(true);
  };

  const handleRecordDecision = async (e: React.FormEvent) => {
    e.preventDefault();
    const cleanTitle = title.trim();
    if (!cleanTitle) return;
    setSaving(true);
    setError(null);
    try {
      const alternatives = alternativesText
        .split("\n")
        .map((line) => line.trim())
        .filter(Boolean);
      const created = await transport.createDecision(projectId, {
        title: cleanTitle,
        body: body.trim(),
        alternatives,
        status,
        epic_id: linkedEpicId || null,
        task_id: linkedTaskId || null,
        question_id: linkedQuestionId || null,
      });
      if (supersedeTargetId) {
        await transport.supersedeDecision(
          projectId,
          supersedeTargetId,
          created.id,
        );
      }
      setShowCreateModal(false);
      setSupersedeTargetId(null);
      await loadDecisions(true);
      await onRefreshProject();
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to record decision",
      );
    } finally {
      setSaving(false);
    }
  };

  const activeCount = decisions.filter((d) => d.status === "accepted").length;
  const supersededCount = decisions.filter(
    (d) => d.status === "superseded",
  ).length;
  const supersedeTarget = supersedeTargetId
    ? decisionById.get(supersedeTargetId) ?? null
    : null;

  return (
    <div className="flex h-full w-full flex-col overflow-hidden">
      {/* Header */}
      <div className="flex shrink-0 flex-wrap items-center justify-between gap-3 border-b border-zinc-800/80 px-5 py-3">
        <div>
          <h1 className="flex items-center gap-2 text-sm font-medium text-zinc-100">
            <Scale className="h-4 w-4 text-emerald-400" />
            Decisions (D#)
            <span className="rounded-full bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300 tabular-nums">
              {decisions.length}
            </span>
          </h1>
          <p className="mt-0.5 text-xs text-zinc-500">
            Durable architectural and product choices, rationale, and rejected
            alternatives.
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <input
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Search D#, title, rationale..."
            className="w-52 rounded-md border border-zinc-800 bg-zinc-900/70 px-2.5 py-1 text-xs text-zinc-100 placeholder-zinc-500 focus:border-zinc-600 focus:outline-none"
          />
          <button
            type="button"
            onClick={() => openCreateModal()}
            className="inline-flex items-center gap-1.5 rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 transition hover:bg-white"
          >
            <Plus className="h-3.5 w-3.5" />
            Record Decision
          </button>
        </div>
      </div>

      {/* Status Filter Strip */}
      <div className="flex shrink-0 flex-wrap items-center gap-1.5 border-b border-zinc-800/70 bg-zinc-950/70 px-5 py-2">
        {(
          [
            { key: "all", label: "All", count: decisions.length },
            { key: "active", label: "Active", count: activeCount },
            {
              key: "proposed",
              label: "Proposed",
              count: decisions.filter((d) => d.status === "proposed").length,
            },
            { key: "superseded", label: "Superseded", count: supersededCount },
            {
              key: "rejected",
              label: "Rejected",
              count: decisions.filter((d) => d.status === "rejected").length,
            },
          ] as Array<{ key: StatusFilter; label: string; count: number }>
        ).map((tab) => (
          <button
            key={tab.key}
            type="button"
            onClick={() => setStatusFilter(tab.key)}
            className={`inline-flex items-center gap-1.5 rounded-md border px-2 py-0.5 text-[11px] font-medium transition ${
              statusFilter === tab.key
                ? "border-zinc-600 bg-zinc-800 text-zinc-100"
                : "border-zinc-800/80 bg-zinc-900/40 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
            }`}
          >
            <span>{tab.label}</span>
            <span className="font-mono text-[10px] text-zinc-500 tabular-nums">
              {tab.count}
            </span>
          </button>
        ))}
      </div>

      {error && (
        <div className="mx-5 mt-3 flex shrink-0 items-center gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
          <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
          <span>{error}</span>
        </div>
      )}

      {/* Decision Cards */}
      <div className="min-h-0 flex-1 overflow-y-auto px-5 py-4">
        {loading && decisions.length === 0 ? (
          <div className="flex items-center gap-2 py-10 text-xs text-zinc-500">
            <Loader2 className="h-4 w-4 animate-spin" />
            Loading decisions...
          </div>
        ) : filteredDecisions.length === 0 ? (
          <div className="rounded-xl border border-dashed border-zinc-800 bg-zinc-900/20 px-6 py-10 text-center space-y-2">
            <Scale className="mx-auto h-5 w-5 text-zinc-600" />
            <div className="text-xs font-medium text-zinc-300">
              No decisions recorded yet
            </div>
            <p className="text-[11px] text-zinc-500">
              Capture key architectural choices, trade-offs, and rejected
              alternatives so humans and agents stay aligned.
            </p>
            <button
              type="button"
              onClick={() => openCreateModal()}
              className="mt-1 inline-flex items-center gap-1 rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white"
            >
              <Plus className="h-3.5 w-3.5" />
              Record First Decision
            </button>
          </div>
        ) : (
          <div className="space-y-3">
            {filteredDecisions.map((dec) => {
              const badge = STATUS_BADGE[dec.status] ?? STATUS_BADGE.accepted;
              const decidedBy = dec.decided_by
                ? principalLabelById.get(dec.decided_by) ?? dec.decided_by
                : null;
              const supersededBy = dec.superseded_by_decision_id
                ? decisionById.get(dec.superseded_by_decision_id)
                : null;
              const linkedEpic = dec.epic_id ? epicById.get(dec.epic_id) : null;
              const linkedTask = dec.task_id ? taskById.get(dec.task_id) : null;
              const linkedQ = dec.question_id
                ? questionById.get(dec.question_id)
                : null;
              const chatOpen = Boolean(openChatIds[dec.id]);

              return (
                <article
                  key={dec.id}
                  className={`rounded-lg border px-4 py-3.5 space-y-3 transition ${
                    dec.status === "superseded" || dec.status === "rejected"
                      ? "border-zinc-800/70 bg-zinc-950/60 opacity-85"
                      : "border-zinc-800/90 bg-zinc-900/30"
                  }`}
                >
                  {/* Top Meta Row */}
                  <div className="flex flex-wrap items-start justify-between gap-2">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="rounded border border-emerald-500/30 bg-emerald-500/10 px-1.5 py-0.5 font-mono text-[11px] font-semibold text-emerald-300">
                        D{dec.num}
                      </span>
                      <span
                        className={`rounded border px-1.5 py-0.5 text-[10px] font-medium ${badge.cls}`}
                      >
                        {badge.label}
                      </span>
                      {supersededBy && (
                        <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                          superseded by D{supersededBy.num}
                        </span>
                      )}
                      {linkedEpic && (
                        <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                          E{linkedEpic.num}
                        </span>
                      )}
                      {linkedTask && (
                        <button
                          type="button"
                          onClick={() => onOpenTask?.(linkedTask.id)}
                          className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-sky-300 hover:border-sky-500/40"
                        >
                          #{linkedTask.code}
                        </button>
                      )}
                      {linkedQ && (
                        <span className="rounded border border-rose-500/25 bg-rose-500/10 px-1.5 py-0.5 font-mono text-[10px] text-rose-300">
                          Q{linkedQ.num}
                        </span>
                      )}
                      {decidedBy && (
                        <span className="font-mono text-[11px] text-zinc-500">
                          by {decidedBy}
                        </span>
                      )}
                    </div>

                    <div className="flex items-center gap-2">
                      <span
                        title={new Date(dec.created_at_ms).toISOString()}
                        className="inline-flex items-center gap-1 text-[11px] text-zinc-500 tabular-nums"
                      >
                        <Clock className="h-3 w-3 text-zinc-600" />
                        {formatRelativeTime(dec.created_at_ms)}
                      </span>
                      {dec.status !== "superseded" && (
                        <button
                          type="button"
                          onClick={() => openCreateModal(dec)}
                          title={`Supersede D${dec.num} with a newer decision`}
                          className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-400 transition hover:border-zinc-700 hover:text-zinc-200"
                        >
                          <ArrowRightLeft className="h-3 w-3" />
                          Supersede
                        </button>
                      )}
                      <button
                        type="button"
                        onClick={() =>
                          setOpenChatIds((prev) => ({
                            ...prev,
                            [dec.id]: !prev[dec.id],
                          }))
                        }
                        className={`inline-flex items-center gap-1 rounded-md border px-2 py-1 text-[11px] transition ${
                          chatOpen
                            ? "border-indigo-500/40 bg-indigo-500/15 text-indigo-200"
                            : "border-zinc-800 bg-zinc-950 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
                        }`}
                      >
                        <MessageSquare className="h-3 w-3" />
                        Chat
                      </button>
                    </div>
                  </div>

                  {/* Choice / Title */}
                  <h2
                    className={`text-sm font-semibold ${
                      dec.status === "superseded"
                        ? "text-zinc-400 line-through"
                        : "text-zinc-100"
                    }`}
                  >
                    {dec.title}
                  </h2>

                  {/* Rationale / Why */}
                  {dec.body && dec.body.trim().length > 0 && (
                    <div className="rounded-md border border-zinc-800/80 bg-zinc-950/60 px-3 py-2.5">
                      <div className="mb-1 text-[10px] font-medium uppercase tracking-wider text-zinc-500">
                        Why / Context
                      </div>
                      <MarkdownText text={dec.body} className="text-zinc-300" />
                    </div>
                  )}

                  {/* Alternatives Considered */}
                  {dec.alternatives.length > 0 && (
                    <div className="space-y-1.5">
                      <div className="text-[10px] font-medium uppercase tracking-wider text-zinc-500">
                        Alternatives Considered ({dec.alternatives.length})
                      </div>
                      <ul className="space-y-1">
                        {dec.alternatives.map((alt, idx) => (
                          <li
                            key={`${dec.id}-alt-${idx}`}
                            className="flex items-start gap-2 rounded-md border border-zinc-800/70 bg-zinc-950/40 px-2.5 py-1.5"
                          >
                            <span className="mt-1 h-1.5 w-1.5 shrink-0 rounded-full bg-zinc-600" />
                            <MarkdownText
                              text={alt}
                              compact
                              className="min-w-0 flex-1 text-zinc-400"
                            />
                          </li>
                        ))}
                      </ul>
                    </div>
                  )}

                  {/* Inline Decision Entity Chat */}
                  {chatOpen && (
                    <div className="pt-1">
                      <EntityChatPanel
                        transport={transport}
                        projectId={projectId}
                        entityKind="decision"
                        entityId={dec.id}
                        entityLabel={`D${dec.num}`}
                        currentPrincipal={currentPrincipal}
                        agents={agents}
                        liveTick={liveTick}
                        compact
                        onMessageSent={() => void onRefreshProject()}
                      />
                    </div>
                  )}
                </article>
              );
            })}
          </div>
        )}
      </div>

      {/* RECORD DECISION MODAL */}
      {showCreateModal && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 px-4 backdrop-blur-xs">
          <div className="w-full max-w-lg rounded-xl border border-zinc-800 bg-zinc-950 p-5 shadow-2xl">
            <div className="mb-3 flex items-center justify-between">
              <span className="flex items-center gap-2 text-sm font-medium text-zinc-100">
                <CheckCircle2 className="h-4 w-4 text-emerald-400" />
                {supersedeTarget
                  ? `Record Decision Superseding D${supersedeTarget.num}`
                  : "Record Decision (D#)"}
              </span>
              <button
                type="button"
                onClick={() => setShowCreateModal(false)}
                className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            {supersedeTarget && (
              <div className="mb-3 rounded-md border border-amber-500/30 bg-amber-500/10 px-3 py-2 text-[11px] text-amber-200">
                Saving will mark{" "}
                <span className="font-mono font-semibold">
                  D{supersedeTarget.num}
                </span>{" "}
                ({supersedeTarget.title}) as superseded.
              </div>
            )}

            <form onSubmit={handleRecordDecision} className="space-y-3">
              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  Choice / Title
                </label>
                <input
                  type="text"
                  required
                  autoFocus
                  value={title}
                  onChange={(e) => setTitle(e.target.value)}
                  placeholder="e.g. Use pure-React AST Markdown renderer"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>

              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  Why / Rationale (Markdown supported)
                </label>
                <textarea
                  rows={4}
                  value={body}
                  onChange={(e) => setBody(e.target.value)}
                  placeholder="Context, constraints, trade-offs, and why we chose this path..."
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>

              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  Alternatives Considered (one per line, e.g.{" "}
                  <span className="font-mono">Option: why not</span>)
                </label>
                <textarea
                  rows={3}
                  value={alternativesText}
                  onChange={(e) => setAlternativesText(e.target.value)}
                  placeholder={"Option A: too slow for mobile\nOption B: breaks offline mode"}
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>

              <div className="grid grid-cols-2 gap-2.5">
                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">Status</label>
                  <select
                    value={status}
                    onChange={(e) => setStatus(e.target.value as DecisionStatus)}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value="accepted">Active (Accepted)</option>
                    <option value="proposed">Proposed</option>
                  </select>
                </div>

                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">
                    Link Epic (optional)
                  </label>
                  <select
                    value={linkedEpicId}
                    onChange={(e) => setLinkedEpicId(e.target.value)}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value="">(None)</option>
                    {epics.map((ep) => (
                      <option key={ep.id} value={ep.id}>
                        E{ep.num} · {ep.title}
                      </option>
                    ))}
                  </select>
                </div>
              </div>

              <div className="grid grid-cols-2 gap-2.5">
                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">
                    Link Task (optional)
                  </label>
                  <select
                    value={linkedTaskId}
                    onChange={(e) => setLinkedTaskId(e.target.value)}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value="">(None)</option>
                    {tasks
                      .filter((t) => t.deleted_at_ms === null)
                      .slice(0, 60)
                      .map((t) => (
                        <option key={t.id} value={t.id}>
                          #{t.code} · {t.title}
                        </option>
                      ))}
                  </select>
                </div>

                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">
                    Resolves Question (optional)
                  </label>
                  <select
                    value={linkedQuestionId}
                    onChange={(e) => setLinkedQuestionId(e.target.value)}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value="">(None)</option>
                    {questions.map((q) => (
                      <option key={q.id} value={q.id}>
                        Q{q.num} · {q.title}
                      </option>
                    ))}
                  </select>
                </div>
              </div>

              <div className="flex justify-end gap-2 pt-1">
                <button
                  type="button"
                  onClick={() => setShowCreateModal(false)}
                  className="rounded-lg border border-zinc-800 px-3 py-1.5 text-xs text-zinc-400 hover:text-zinc-200"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={saving || !title.trim()}
                  className="rounded-lg bg-zinc-100 px-3.5 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white disabled:opacity-50"
                >
                  {saving ? "Recording..." : "Record Decision"}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}
    </div>
  );
}
