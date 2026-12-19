import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  ArrowLeft,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  Copy,
  Download,
  ExternalLink,
  FileCode2,
  FileText,
  GitCommit,
  History,
  Link2,
  Loader2,
  MessageSquare,
  Plus,
  RotateCcw,
  Search,
  Send,
  ShieldCheck,
  Trash2,
  X,
} from "lucide-react";
import { useBackHandler } from "../lib/backStack";
import { sanitizeHttpUrl } from "../lib/markdown";
import { formatRelativeTime } from "../lib/workflow";
import type { EstadoTransport } from "../transport/types";
import type {
  AgentRosterEntry,
  Artifact,
  ArtifactDetail,
  ArtifactKind,
  ArtifactStatus,
  Epic,
  Principal,
  Question,
  Task,
} from "../types/estado";
import { EntityChatPanel } from "./EntityChatPanel";
import { MarkdownText } from "./MarkdownText";

export interface ArtifactsViewProps {
  transport: EstadoTransport;
  projectId: string;
  currentPrincipal: Principal;
  agents: AgentRosterEntry[];
  tasks: Task[];
  epics: Epic[];
  questions: Question[];
  liveTick?: number;
  focusArtifactRef?: string | null;
  onFocusArtifactHandled?: () => void;
  onRefreshProject: () => Promise<void>;
  onOpenTask?: (taskId: string) => void;
  onOpenEpic?: (epicId: string) => void;
  onOpenQuestionNum?: (questionNum: number) => void;
  onOpenDecisions?: () => void;
}

type KindFilter = "all" | ArtifactKind;
type StatusFilter = "all" | ArtifactStatus;

export const ARTIFACT_KIND_META: Record<
  ArtifactKind,
  { label: string; plural: string; cls: string }
> = {
  plan: {
    label: "Plan",
    plural: "Plans",
    cls: "border-indigo-500/35 bg-indigo-500/12 text-indigo-300",
  },
  report: {
    label: "Report",
    plural: "Reports",
    cls: "border-sky-500/35 bg-sky-500/12 text-sky-300",
  },
  spec: {
    label: "Spec",
    plural: "Specs",
    cls: "border-violet-500/35 bg-violet-500/12 text-violet-300",
  },
  review: {
    label: "Review",
    plural: "Reviews",
    cls: "border-amber-500/35 bg-amber-500/12 text-amber-300",
  },
  verification: {
    label: "Verification",
    plural: "Verification",
    cls: "border-emerald-500/35 bg-emerald-500/12 text-emerald-300",
  },
  diff_summary: {
    label: "Diff",
    plural: "Diffs",
    cls: "border-zinc-600/70 bg-zinc-800/80 text-zinc-200",
  },
  attachment: {
    label: "Attachment",
    plural: "Attachments",
    cls: "border-zinc-700 bg-zinc-900 text-zinc-300",
  },
};

export const ARTIFACT_STATUS_META: Record<
  ArtifactStatus,
  { label: string; cls: string }
> = {
  in_review: {
    label: "In Review",
    cls: "border-amber-500/40 bg-amber-500/15 text-amber-300",
  },
  draft: {
    label: "Draft",
    cls: "border-zinc-700 bg-zinc-900 text-zinc-300",
  },
  approved: {
    label: "Approved",
    cls: "border-emerald-500/40 bg-emerald-500/15 text-emerald-300",
  },
  superseded: {
    label: "Superseded",
    cls: "border-zinc-800 bg-zinc-950 text-zinc-500",
  },
  archived: {
    label: "Archived",
    cls: "border-rose-500/30 bg-rose-500/10 text-rose-300",
  },
};

const KIND_FILTER_CHIPS: Array<{ key: KindFilter; label: string }> = [
  { key: "all", label: "All" },
  { key: "plan", label: "Plans" },
  { key: "report", label: "Reports" },
  { key: "spec", label: "Specs" },
  { key: "review", label: "Reviews" },
  { key: "verification", label: "Verification" },
  { key: "diff_summary", label: "Diffs" },
];

const STATUS_FILTER_OPTIONS: Array<{ key: StatusFilter; label: string }> = [
  { key: "all", label: "All Statuses" },
  { key: "in_review", label: "In Review" },
  { key: "draft", label: "Draft" },
  { key: "approved", label: "Approved" },
  { key: "superseded", label: "Superseded" },
];

function copyMarkdownToClipboard(value: string): Promise<boolean> {
  if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
    return navigator.clipboard
      .writeText(value)
      .then(() => true)
      .catch(() => false);
  }
  if (typeof document === "undefined") return Promise.resolve(false);
  try {
    const textarea = document.createElement("textarea");
    textarea.value = value;
    textarea.setAttribute("readonly", "");
    textarea.style.position = "fixed";
    textarea.style.opacity = "0";
    document.body.appendChild(textarea);
    textarea.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(textarea);
    return Promise.resolve(ok);
  } catch {
    return Promise.resolve(false);
  }
}

function downloadMarkdownFile(code: string, title: string, content: string) {
  if (typeof document === "undefined" || typeof URL === "undefined") return;
  const slug = title
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48);
  const filename = `${code.toLowerCase()}${slug ? `-${slug}` : ""}.md`;
  const blob = new Blob([content], { type: "text/markdown;charset=utf-8" });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename;
  document.body.appendChild(anchor);
  anchor.click();
  document.body.removeChild(anchor);
  URL.revokeObjectURL(url);
}

function matchesArtifactRef(art: Artifact, ref: string): boolean {
  const trimmed = ref.trim();
  if (!trimmed) return false;
  if (art.id === trimmed) return true;
  const upper = trimmed.toUpperCase();
  if (art.code.toUpperCase() === upper) return true;
  const m = upper.match(/^A?(\d+)$/);
  if (m && art.num === Number.parseInt(m[1], 10)) return true;
  return false;
}

export function ArtifactsView({
  transport,
  projectId,
  currentPrincipal,
  agents,
  tasks,
  epics,
  questions,
  liveTick = 0,
  focusArtifactRef = null,
  onFocusArtifactHandled,
  onRefreshProject,
  onOpenTask,
  onOpenEpic,
  onOpenQuestionNum,
  onOpenDecisions,
}: ArtifactsViewProps) {
  const [artifacts, setArtifacts] = useState<Artifact[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [kindFilter, setKindFilter] = useState<KindFilter>("all");
  const [statusFilter, setStatusFilter] = useState<StatusFilter>("all");
  const [query, setQuery] = useState("");

  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [mobileReaderOpen, setMobileReaderOpen] = useState(false);
  const [detail, setDetail] = useState<ArtifactDetail | null>(null);
  const [detailLoading, setDetailLoading] = useState(false);
  const [selectedVersion, setSelectedVersion] = useState<number | null>(null);

  const [copiedMd, setCopiedMd] = useState(false);
  const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const [discussionOpen, setDiscussionOpen] = useState(false);

  // Review / approval action bar state
  const [reviewNote, setReviewNote] = useState("");
  const [actionBusy, setActionBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);

  // Create Artifact modal state
  const [createOpen, setCreateOpen] = useState(false);
  const [newKind, setNewKind] = useState<ArtifactKind>("plan");
  const [newStatus, setNewStatus] = useState<ArtifactStatus>("in_review");
  const [newTitle, setNewTitle] = useState("");
  const [newSummary, setNewSummary] = useState("");
  const [newContentMd, setNewContentMd] = useState("");
  const [newLinkedTaskId, setNewLinkedTaskId] = useState("");
  const [newLinkedEpicId, setNewLinkedEpicId] = useState("");
  const [newRepoPath, setNewRepoPath] = useState("");
  const [creating, setCreating] = useState(false);
  const [createError, setCreateError] = useState<string | null>(null);

  useBackHandler(mobileReaderOpen, () => setMobileReaderOpen(false));
  useBackHandler(createOpen, () => {
    if (!creating) setCreateOpen(false);
  });

  useEffect(() => {
    return () => {
      if (copyTimerRef.current !== null) {
        clearTimeout(copyTimerRef.current);
      }
    };
  }, []);

  const loadArtifacts = useCallback(
    async (silent = false) => {
      if (!projectId) return;
      if (!silent) setLoading(true);
      setError(null);
      try {
        const list = await transport.listArtifacts(projectId);
        setArtifacts(list);
      } catch (err) {
        setError(
          err instanceof Error ? err.message : "Failed to load artifacts",
        );
      } finally {
        setLoading(false);
      }
    },
    [transport, projectId],
  );

  useEffect(() => {
    void loadArtifacts(false);
  }, [loadArtifacts]);

  useEffect(() => {
    if (liveTick > 0) {
      void loadArtifacts(true);
    }
  }, [liveTick, loadArtifacts]);

  const loadDetail = useCallback(
    async (artifactRef: string, silent = false) => {
      if (!projectId || !artifactRef) return;
      if (!silent) setDetailLoading(true);
      try {
        const d = await transport.getArtifact(projectId, artifactRef);
        setDetail(d);
        setSelectedVersion((prev) =>
          prev !== null && d.revisions.some((r) => r.version === prev)
            ? prev
            : d.version,
        );
      } catch (err) {
        if (!silent) {
          setActionError(
            err instanceof Error
              ? err.message
              : "Failed to load artifact detail",
          );
        }
      } finally {
        setDetailLoading(false);
      }
    },
    [transport, projectId],
  );

  // Handle external focusArtifactRef (A# clicks, task evidence chips, inbox items, Cmd+K hits)
  useEffect(() => {
    if (!focusArtifactRef) return;
    const match = artifacts.find((a) => matchesArtifactRef(a, focusArtifactRef));
    if (match) {
      setKindFilter("all");
      setStatusFilter("all");
      setQuery("");
      setSelectedId(match.id);
      setSelectedVersion(null);
      setMobileReaderOpen(true);
      onFocusArtifactHandled?.();
      return;
    }
    if (!loading) {
      // Fallback: fetch directly in case the artifact was just created
      void transport
        .getArtifact(projectId, focusArtifactRef)
        .then((d) => {
          setDetail(d);
          setSelectedId(d.id);
          setSelectedVersion(d.version);
          setMobileReaderOpen(true);
          void loadArtifacts(true);
        })
        .catch(() => {})
        .finally(() => {
          onFocusArtifactHandled?.();
        });
    }
  }, [
    focusArtifactRef,
    artifacts,
    loading,
    projectId,
    transport,
    loadArtifacts,
    onFocusArtifactHandled,
  ]);

  const filteredArtifacts = useMemo(() => {
    const q = query.trim().toLowerCase();
    return artifacts.filter((a) => {
      if (kindFilter !== "all" && a.kind !== kindFilter) return false;
      if (statusFilter !== "all" && a.status !== statusFilter) return false;
      if (!q) return true;
      const hay = [
        a.code,
        `a${a.num}`,
        a.title,
        a.summary,
        a.kind,
        a.status,
        a.created_by_handle ?? "",
        a.repo_path ?? "",
        a.content_md,
      ]
        .join(" ")
        .toLowerCase();
      return hay.includes(q);
    });
  }, [artifacts, kindFilter, statusFilter, query]);

  // Keep a valid selected artifact on desktop when list loads
  useEffect(() => {
    if (selectedId && artifacts.some((a) => a.id === selectedId)) return;
    if (filteredArtifacts.length > 0 && !focusArtifactRef) {
      setSelectedId(filteredArtifacts[0].id);
    } else if (artifacts.length === 0) {
      setSelectedId(null);
      setDetail(null);
    }
  }, [artifacts, filteredArtifacts, selectedId, focusArtifactRef]);

  const selectedSummary = useMemo(
    () => artifacts.find((a) => a.id === selectedId) ?? null,
    [artifacts, selectedId],
  );

  useEffect(() => {
    if (!selectedId) {
      setDetail(null);
      return;
    }
    setReviewNote("");
    setActionError(null);
    setSelectedVersion(null);
    void loadDetail(selectedId, false);
  }, [selectedId, loadDetail]);

  // Refresh selected detail when liveTick updates
  useEffect(() => {
    if (liveTick > 0 && selectedId) {
      void loadDetail(selectedId, true);
    }
  }, [liveTick, selectedId, loadDetail]);

  const principalLabelById = useMemo(() => {
    const map = new Map<string, string>();
    map.set(currentPrincipal.id, `@${currentPrincipal.handle}`);
    for (const a of agents) {
      map.set(a.principal_id, `@${a.handle}`);
    }
    return map;
  }, [agents, currentPrincipal]);

  const taskById = useMemo(() => new Map(tasks.map((t) => [t.id, t])), [tasks]);
  const epicById = useMemo(() => new Map(epics.map((e) => [e.id, e])), [epics]);
  const questionById = useMemo(
    () => new Map(questions.map((q) => [q.id, q])),
    [questions],
  );

  const activeArtifact: Artifact | null =
    detail && detail.id === selectedId ? detail : selectedSummary;

  const sortedRevisions = useMemo(() => {
    if (!detail || detail.id !== selectedId) return [];
    return [...detail.revisions].sort((a, b) => b.version - a.version);
  }, [detail, selectedId]);

  const activeRevision = useMemo(() => {
    if (!activeArtifact) return null;
    if (selectedVersion === null || selectedVersion === activeArtifact.version) {
      return null;
    }
    return sortedRevisions.find((r) => r.version === selectedVersion) ?? null;
  }, [activeArtifact, selectedVersion, sortedRevisions]);

  const displayedTitle = activeRevision?.title ?? activeArtifact?.title ?? "";
  const displayedSummary =
    activeRevision?.summary ?? activeArtifact?.summary ?? "";
  const displayedContentMd =
    activeRevision?.content_md ?? activeArtifact?.content_md ?? "";
  const displayedStatus =
    activeRevision?.status ?? activeArtifact?.status ?? "draft";
  const displayedVersion =
    activeRevision?.version ?? activeArtifact?.version ?? 1;
  const isViewingOldRevision =
    activeArtifact !== null &&
    activeRevision !== null &&
    activeRevision.version !== activeArtifact.version;

  const handleSelectArtifact = (art: Artifact) => {
    setSelectedId(art.id);
    setMobileReaderOpen(true);
  };

  const handleCopyMarkdown = async () => {
    if (!activeArtifact) return;
    const ok = await copyMarkdownToClipboard(displayedContentMd);
    if (!ok) return;
    setCopiedMd(true);
    if (copyTimerRef.current !== null) {
      clearTimeout(copyTimerRef.current);
    }
    copyTimerRef.current = setTimeout(() => {
      setCopiedMd(false);
      copyTimerRef.current = null;
    }, 1800);
  };

  const handleApproveVerdict = async (
    verdict: "approved" | "changes_requested" | "rejected",
  ) => {
    if (!activeArtifact) return;
    setActionBusy(true);
    setActionError(null);
    try {
      await transport.approveArtifact(projectId, activeArtifact.id, {
        verdict,
        note: reviewNote.trim() || undefined,
      });
      setReviewNote("");
      await Promise.all([
        loadArtifacts(true),
        loadDetail(activeArtifact.id, true),
        onRefreshProject(),
      ]);
    } catch (err) {
      setActionError(
        err instanceof Error ? err.message : "Failed to record review verdict",
      );
    } finally {
      setActionBusy(false);
    }
  };

  const handleSubmitForReview = async () => {
    if (!activeArtifact) return;
    setActionBusy(true);
    setActionError(null);
    try {
      await transport.updateArtifact(projectId, activeArtifact.id, {
        status: "in_review",
      });
      await Promise.all([
        loadArtifacts(true),
        loadDetail(activeArtifact.id, true),
        onRefreshProject(),
      ]);
    } catch (err) {
      setActionError(
        err instanceof Error ? err.message : "Failed to submit for review",
      );
    } finally {
      setActionBusy(false);
    }
  };

  const handleDeleteArtifact = async () => {
    if (!activeArtifact) return;
    setActionBusy(true);
    setActionError(null);
    try {
      await transport.deleteArtifact(projectId, activeArtifact.id);
      setSelectedId(null);
      setDetail(null);
      setMobileReaderOpen(false);
      await Promise.all([loadArtifacts(true), onRefreshProject()]);
    } catch (err) {
      setActionError(
        err instanceof Error ? err.message : "Failed to delete artifact",
      );
    } finally {
      setActionBusy(false);
    }
  };

  const openCreateModal = () => {
    setNewKind("plan");
    setNewStatus("in_review");
    setNewTitle("");
    setNewSummary("");
    setNewContentMd("");
    setNewLinkedTaskId("");
    setNewLinkedEpicId("");
    setNewRepoPath("");
    setCreateError(null);
    setCreateOpen(true);
  };

  const handleCreateArtifact = async (e: React.FormEvent) => {
    e.preventDefault();
    const title = newTitle.trim();
    if (!title) return;
    setCreating(true);
    setCreateError(null);
    try {
      const created = await transport.createArtifact(projectId, {
        kind: newKind,
        status: newStatus,
        title,
        summary: newSummary.trim() || undefined,
        content_md: newContentMd,
        repo_path: newRepoPath.trim() || null,
        entity_kind: newLinkedTaskId
          ? "task"
          : newLinkedEpicId
            ? "epic"
            : null,
        entity_id: newLinkedTaskId || newLinkedEpicId || null,
      });
      setCreateOpen(false);
      setKindFilter("all");
      setStatusFilter("all");
      await loadArtifacts(true);
      setSelectedId(created.id);
      setMobileReaderOpen(true);
      await onRefreshProject();
    } catch (err) {
      setCreateError(
        err instanceof Error ? err.message : "Failed to create artifact",
      );
    } finally {
      setCreating(false);
    }
  };

  const renderLinkedEntityChip = (art: Artifact) => {
    if (!art.entity_kind || !art.entity_id) return null;
    if (art.entity_kind === "task") {
      const task = taskById.get(art.entity_id);
      const label = task ? `#${task.code} ${task.title}` : `Task ${art.entity_id}`;
      return (
        <button
          type="button"
          onClick={() => onOpenTask?.(art.entity_id!)}
          title={`Open ${label}`}
          className="inline-flex max-w-[240px] items-center gap-1 rounded border border-sky-500/35 bg-sky-500/10 px-2 py-0.5 font-mono text-[10px] font-medium text-sky-300 transition hover:border-sky-400/60 hover:bg-sky-500/20"
        >
          <Link2 className="h-2.5 w-2.5 shrink-0" />
          <span className="truncate">
            {task ? `#${task.code}` : art.entity_id}
          </span>
        </button>
      );
    }
    if (art.entity_kind === "epic") {
      const epic = epicById.get(art.entity_id);
      return (
        <button
          type="button"
          onClick={() => onOpenEpic?.(art.entity_id!)}
          title={epic ? `Open E${epic.num}: ${epic.title}` : "Open Epic"}
          className="inline-flex items-center gap-1 rounded border border-indigo-500/35 bg-indigo-500/10 px-2 py-0.5 font-mono text-[10px] font-medium text-indigo-300 transition hover:border-indigo-400/60 hover:bg-indigo-500/20"
        >
          <Link2 className="h-2.5 w-2.5 shrink-0" />
          <span>{epic ? `E${epic.num}` : art.entity_id}</span>
        </button>
      );
    }
    if (art.entity_kind === "question") {
      const q = questionById.get(art.entity_id);
      return (
        <button
          type="button"
          onClick={() => {
            if (q && onOpenQuestionNum) onOpenQuestionNum(q.num);
          }}
          title={q ? `Open Q${q.num}: ${q.title}` : "Open Question"}
          className="inline-flex items-center gap-1 rounded border border-rose-500/35 bg-rose-500/10 px-2 py-0.5 font-mono text-[10px] font-medium text-rose-300 transition hover:border-rose-400/60 hover:bg-rose-500/20"
        >
          <Link2 className="h-2.5 w-2.5 shrink-0" />
          <span>{q ? `Q${q.num}` : art.entity_id}</span>
        </button>
      );
    }
    if (art.entity_kind === "decision") {
      return (
        <button
          type="button"
          onClick={() => onOpenDecisions?.()}
          title="Open Decisions"
          className="inline-flex items-center gap-1 rounded border border-emerald-500/35 bg-emerald-500/10 px-2 py-0.5 font-mono text-[10px] font-medium text-emerald-300 transition hover:border-emerald-400/60 hover:bg-emerald-500/20"
        >
          <Link2 className="h-2.5 w-2.5 shrink-0" />
          <span>Decision</span>
        </button>
      );
    }
    return (
      <span className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-900 px-2 py-0.5 font-mono text-[10px] text-zinc-400">
        <Link2 className="h-2.5 w-2.5 shrink-0" />
        {art.entity_kind}
      </span>
    );
  };

  const inReviewCount = useMemo(
    () => artifacts.filter((a) => a.status === "in_review").length,
    [artifacts],
  );

  const safeExternalUrl = activeArtifact?.external_url
    ? sanitizeHttpUrl(activeArtifact.external_url)
    : null;

  return (
    <div className="flex h-full w-full flex-col overflow-hidden">
      {/* Top Header */}
      <div className="flex shrink-0 flex-wrap items-center justify-between gap-3 border-b border-zinc-800/80 px-5 py-3">
        <div>
          <h1 className="flex items-center gap-2 text-sm font-medium text-zinc-100">
            <FileText className="h-4 w-4 text-emerald-400" />
            Artifacts (A#)
            <span className="rounded-full bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300 tabular-nums">
              {artifacts.length}
            </span>
            {inReviewCount > 0 && (
              <span className="rounded-full border border-amber-500/35 bg-amber-500/15 px-2 py-0.5 font-mono text-[10px] text-amber-300 tabular-nums">
                {inReviewCount} in review
              </span>
            )}
          </h1>
          <p className="mt-0.5 text-xs text-zinc-500">
            Versioned plans, specs, code reviews, verification evidence, and reports.
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <div className="relative">
            <Search className="pointer-events-none absolute left-2.5 top-1/2 h-3.5 w-3.5 -translate-y-1/2 text-zinc-500" />
            <input
              type="text"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
              placeholder="Search A#, title, markdown..."
              className="w-52 rounded-md border border-zinc-800 bg-zinc-900/70 py-1 pl-8 pr-2.5 text-xs text-zinc-100 placeholder-zinc-500 focus:border-zinc-600 focus:outline-none"
            />
          </div>
          <select
            value={statusFilter}
            onChange={(e) => setStatusFilter(e.target.value as StatusFilter)}
            aria-label="Filter artifacts by status"
            className="rounded-md border border-zinc-800 bg-zinc-900/70 px-2.5 py-1 text-xs text-zinc-200 focus:border-zinc-600 focus:outline-none"
          >
            {STATUS_FILTER_OPTIONS.map((opt) => (
              <option key={opt.key} value={opt.key}>
                {opt.label}
              </option>
            ))}
          </select>
          <button
            type="button"
            onClick={openCreateModal}
            className="inline-flex items-center gap-1.5 rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 transition hover:bg-white"
          >
            <Plus className="h-3.5 w-3.5" />
            New Artifact
          </button>
        </div>
      </div>

      {/* Kind Filter Chip Strip */}
      <div className="flex shrink-0 items-center gap-1.5 overflow-x-auto border-b border-zinc-800/70 bg-zinc-950/70 px-5 py-2">
        {KIND_FILTER_CHIPS.map((chip) => {
          const count =
            chip.key === "all"
              ? artifacts.length
              : artifacts.filter((a) => a.kind === chip.key).length;
          return (
            <button
              key={chip.key}
              type="button"
              onClick={() => setKindFilter(chip.key)}
              className={`inline-flex shrink-0 items-center gap-1.5 rounded-md border px-2 py-0.5 text-[11px] font-medium transition ${
                kindFilter === chip.key
                  ? "border-zinc-600 bg-zinc-800 text-zinc-100"
                  : "border-zinc-800/80 bg-zinc-900/40 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
              }`}
            >
              <span>{chip.label}</span>
              <span className="font-mono text-[10px] text-zinc-500 tabular-nums">
                {count}
              </span>
            </button>
          );
        })}
      </div>

      {error && (
        <div className="mx-5 mt-3 flex shrink-0 items-center gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
          <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
          <span>{error}</span>
        </div>
      )}

      {/* Split-Pane Browser + Document Reader */}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {/* LEFT PANE: Scannable Artifact List */}
        <aside
          className={`flex min-h-0 flex-col border-r border-zinc-800/80 bg-zinc-950/60 lg:w-[340px] lg:shrink-0 xl:w-[380px] ${
            mobileReaderOpen ? "hidden lg:flex" : "flex w-full"
          }`}
        >
          <div className="min-h-0 flex-1 overflow-y-auto divide-y divide-zinc-800/70">
            {loading && artifacts.length === 0 ? (
              <div className="flex items-center gap-2 px-5 py-10 text-xs text-zinc-500">
                <Loader2 className="h-4 w-4 animate-spin" />
                Loading artifacts...
              </div>
            ) : filteredArtifacts.length === 0 ? (
              <div className="space-y-2 px-5 py-10 text-center">
                <FileText className="mx-auto h-5 w-5 text-zinc-600" />
                <div className="text-xs font-medium text-zinc-300">
                  {artifacts.length === 0
                    ? "No artifacts published yet"
                    : "No matching artifacts"}
                </div>
                <p className="text-[11px] text-zinc-500">
                  {artifacts.length === 0
                    ? "Publish plans, specs, code reviews, or verification reports so humans and agents can review them cleanly."
                    : "Try clearing a kind, status, or search filter."}
                </p>
                {artifacts.length === 0 && (
                  <button
                    type="button"
                    onClick={openCreateModal}
                    className="mt-1 inline-flex items-center gap-1 rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white"
                  >
                    <Plus className="h-3.5 w-3.5" />
                    New Artifact
                  </button>
                )}
              </div>
            ) : (
              filteredArtifacts.map((art) => {
                const isSelected = art.id === selectedId;
                const kindMeta =
                  ARTIFACT_KIND_META[art.kind] ?? ARTIFACT_KIND_META.attachment;
                const statusMeta =
                  ARTIFACT_STATUS_META[art.status] ?? ARTIFACT_STATUS_META.draft;
                const authorHandle =
                  art.created_by_handle ??
                  (art.created_by
                    ? principalLabelById
                        .get(art.created_by)
                        ?.replace(/^@/, "") ?? art.created_by
                    : null);
                return (
                  <button
                    key={art.id}
                    type="button"
                    onClick={() => handleSelectArtifact(art)}
                    className={`flex w-full flex-col gap-1.5 border-l-2 px-4 py-3 text-left transition ${
                      isSelected
                        ? "border-l-emerald-400 bg-zinc-900/90"
                        : art.status === "in_review"
                          ? "border-l-amber-400/60 hover:bg-zinc-900/50"
                          : "border-l-transparent hover:bg-zinc-900/40"
                    }`}
                  >
                    <div className="flex flex-wrap items-center justify-between gap-1.5">
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="rounded border border-emerald-500/35 bg-emerald-500/10 px-1.5 py-0.2 font-mono text-[10px] font-semibold text-emerald-300">
                          {art.code}
                        </span>
                        <span
                          className={`rounded border px-1.5 py-0.2 text-[10px] font-medium ${kindMeta.cls}`}
                        >
                          {kindMeta.label}
                        </span>
                        <span
                          className={`rounded border px-1.5 py-0.2 text-[10px] font-medium ${statusMeta.cls}`}
                        >
                          {statusMeta.label}
                        </span>
                      </div>
                      <span className="font-mono text-[10px] text-zinc-500 tabular-nums">
                        v{art.version}
                      </span>
                    </div>

                    <div className="line-clamp-1 text-xs font-medium text-zinc-100">
                      {art.title}
                    </div>

                    {art.summary && (
                      <div className="line-clamp-1 text-[11px] text-zinc-400">
                        {art.summary}
                      </div>
                    )}

                    <div className="flex items-center justify-between gap-2 pt-0.5 text-[10px] text-zinc-500">
                      <span className="truncate font-mono">
                        {authorHandle ? `@${authorHandle}` : "system"}
                      </span>
                      <span className="inline-flex shrink-0 items-center gap-1 tabular-nums">
                        <Clock className="h-2.5 w-2.5 text-zinc-600" />
                        {formatRelativeTime(art.updated_at_ms)}
                      </span>
                    </div>
                  </button>
                );
              })
            )}
          </div>
        </aside>

        {/* RIGHT PANE: Document Reader */}
        <section
          className={`min-h-0 min-w-0 flex-1 flex-col overflow-hidden bg-zinc-950 ${
            mobileReaderOpen ? "flex" : "hidden lg:flex"
          }`}
        >
          {!activeArtifact ? (
            <div className="flex h-full flex-col items-center justify-center gap-2 px-6 text-center text-xs text-zinc-500">
              <FileText className="h-6 w-6 text-zinc-700" />
              <span>Select an artifact from the left to read and review.</span>
            </div>
          ) : (
            <>
              {/* Reader Metadata Toolbar */}
              <div className="shrink-0 space-y-2.5 border-b border-zinc-800/80 bg-zinc-900/30 px-5 py-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() => setMobileReaderOpen(false)}
                      className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-300 hover:bg-zinc-800 lg:hidden"
                    >
                      <ArrowLeft className="h-3.5 w-3.5" />
                      Back
                    </button>
                    <span className="rounded border border-emerald-500/40 bg-emerald-500/15 px-1.5 py-0.5 font-mono text-[11px] font-semibold text-emerald-300">
                      {activeArtifact.code}
                    </span>
                    <span
                      className={`rounded border px-1.5 py-0.5 text-[10px] font-medium ${
                        (
                          ARTIFACT_KIND_META[activeArtifact.kind] ??
                          ARTIFACT_KIND_META.attachment
                        ).cls
                      }`}
                    >
                      {
                        (
                          ARTIFACT_KIND_META[activeArtifact.kind] ??
                          ARTIFACT_KIND_META.attachment
                        ).label
                      }
                    </span>
                    <span
                      className={`rounded border px-1.5 py-0.5 text-[10px] font-medium ${
                        (
                          ARTIFACT_STATUS_META[displayedStatus] ??
                          ARTIFACT_STATUS_META.draft
                        ).cls
                      }`}
                    >
                      {
                        (
                          ARTIFACT_STATUS_META[displayedStatus] ??
                          ARTIFACT_STATUS_META.draft
                        ).label
                      }
                    </span>
                    {renderLinkedEntityChip(activeArtifact)}
                    {activeArtifact.created_by_handle && (
                      <span className="font-mono text-[11px] text-zinc-400">
                        @{activeArtifact.created_by_handle}
                      </span>
                    )}
                    {activeArtifact.commit_sha && (
                      <span className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                        <GitCommit className="h-2.5 w-2.5 text-zinc-500" />
                        {activeArtifact.commit_sha.slice(0, 7)}
                      </span>
                    )}
                  </div>

                  {/* Version Selector + Copy + Download */}
                  <div className="flex flex-wrap items-center gap-1.5">
                    {sortedRevisions.length > 0 && (
                      <div className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300">
                        <History className="h-3 w-3 text-zinc-500" />
                        <select
                          aria-label="Select artifact version"
                          value={displayedVersion}
                          onChange={(e) =>
                            setSelectedVersion(Number(e.target.value))
                          }
                          className="bg-transparent font-mono text-[11px] text-zinc-200 focus:outline-none"
                        >
                          {sortedRevisions.map((rev) => (
                            <option
                              key={rev.id}
                              value={rev.version}
                              className="bg-zinc-950 text-zinc-200"
                            >
                              v{rev.version}
                              {rev.version === activeArtifact.version
                                ? " (Current)"
                                : ""}
                            </option>
                          ))}
                        </select>
                      </div>
                    )}

                    <button
                      type="button"
                      onClick={() => void handleCopyMarkdown()}
                      className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 transition hover:border-zinc-700 hover:text-zinc-100"
                      title="Copy Markdown source"
                    >
                      {copiedMd ? (
                        <>
                          <Check className="h-3 w-3 text-emerald-400" />
                          <span className="text-emerald-300">Copied</span>
                        </>
                      ) : (
                        <>
                          <Copy className="h-3 w-3 text-zinc-400" />
                          <span>Copy Markdown</span>
                        </>
                      )}
                    </button>

                    <button
                      type="button"
                      onClick={() =>
                        downloadMarkdownFile(
                          activeArtifact.code,
                          displayedTitle,
                          displayedContentMd,
                        )
                      }
                      className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 transition hover:border-zinc-700 hover:text-zinc-100"
                      title="Download as .md file"
                    >
                      <Download className="h-3 w-3 text-zinc-400" />
                      <span>Download .md</span>
                    </button>

                    <button
                      type="button"
                      disabled={actionBusy}
                      onClick={() => void handleDeleteArtifact()}
                      title={`Delete ${activeArtifact.code}`}
                      className="inline-flex items-center justify-center rounded-md border border-zinc-800 bg-zinc-950 p-1 text-zinc-500 transition hover:border-rose-500/40 hover:text-rose-300 disabled:opacity-40"
                    >
                      <Trash2 className="h-3.5 w-3.5" />
                    </button>
                  </div>
                </div>

                {/* Title + Repo Path / External URL */}
                <div className="space-y-1">
                  <h2 className="text-base font-semibold tracking-tight text-zinc-100">
                    {displayedTitle}
                  </h2>
                  {displayedSummary && (
                    <p className="text-xs text-zinc-400">{displayedSummary}</p>
                  )}
                  {(activeArtifact.repo_path || safeExternalUrl) && (
                    <div className="flex flex-wrap items-center gap-2 pt-0.5 text-[11px]">
                      {activeArtifact.repo_path && (
                        <span className="inline-flex items-center gap-1 rounded border border-zinc-800/80 bg-zinc-950/80 px-2 py-0.5 font-mono text-[10px] text-zinc-400">
                          <FileCode2 className="h-3 w-3 text-zinc-500" />
                          {activeArtifact.repo_path}
                        </span>
                      )}
                      {safeExternalUrl && (
                        <a
                          href={safeExternalUrl}
                          target="_blank"
                          rel="noopener noreferrer"
                          className="inline-flex items-center gap-1 text-[11px] text-indigo-300 hover:text-indigo-200 hover:underline"
                        >
                          <ExternalLink className="h-3 w-3" />
                          External Link
                        </a>
                      )}
                    </div>
                  )}
                </div>

                {/* Historical Revision Notice */}
                {isViewingOldRevision && (
                  <div className="flex items-center justify-between gap-2 rounded-md border border-amber-500/35 bg-amber-500/10 px-3 py-1.5 text-[11px] text-amber-200">
                    <span>
                      Viewing historical revision <strong>v{displayedVersion}</strong>{" "}
                      ({formatRelativeTime(activeRevision!.created_at_ms)}).
                    </span>
                    <button
                      type="button"
                      onClick={() => setSelectedVersion(activeArtifact.version)}
                      className="rounded border border-amber-400/40 bg-amber-500/15 px-2 py-0.5 text-[10px] font-medium text-amber-100 hover:bg-amber-500/25"
                    >
                      Jump to Current (v{activeArtifact.version})
                    </button>
                  </div>
                )}

                {/* Review / Approval Action Bar for in_review and draft artifacts */}
                {!isViewingOldRevision &&
                  (activeArtifact.status === "in_review" ||
                    activeArtifact.status === "draft") && (
                    <div className="rounded-lg border border-zinc-800/90 bg-zinc-950/90 p-2.5 space-y-2">
                      <div className="flex flex-wrap items-center justify-between gap-2">
                        <span className="inline-flex items-center gap-1.5 text-[11px] font-medium text-zinc-200">
                          <ShieldCheck
                            className={`h-3.5 w-3.5 ${
                              activeArtifact.status === "in_review"
                                ? "text-amber-400"
                                : "text-zinc-400"
                            }`}
                          />
                          {activeArtifact.status === "in_review"
                            ? "Ready for Human Review"
                            : "Draft Artifact Actions"}
                        </span>
                        {activeArtifact.status === "draft" && (
                          <button
                            type="button"
                            disabled={actionBusy}
                            onClick={() => void handleSubmitForReview()}
                            className="inline-flex items-center gap-1 rounded-md border border-amber-500/40 bg-amber-500/15 px-2.5 py-1 text-[11px] font-medium text-amber-200 transition hover:bg-amber-500/25 disabled:opacity-50"
                          >
                            <Send className="h-3 w-3" />
                            Submit for Review
                          </button>
                        )}
                      </div>
                      <div className="flex flex-wrap items-center gap-2">
                        <input
                          type="text"
                          value={reviewNote}
                          onChange={(e) => setReviewNote(e.target.value)}
                          placeholder="Optional review note (e.g. LGTM, tighten error handling)..."
                          className="min-w-[180px] flex-1 rounded-md border border-zinc-800 bg-zinc-900/80 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                        />
                        <button
                          type="button"
                          disabled={actionBusy}
                          onClick={() => void handleApproveVerdict("approved")}
                          className="inline-flex items-center gap-1 rounded-md bg-emerald-500 px-3 py-1.5 text-xs font-medium text-zinc-950 transition hover:bg-emerald-400 disabled:opacity-50"
                        >
                          <Check className="h-3.5 w-3.5" />
                          Approve
                        </button>
                        <button
                          type="button"
                          disabled={actionBusy}
                          onClick={() =>
                            void handleApproveVerdict("changes_requested")
                          }
                          className="inline-flex items-center gap-1 rounded-md border border-amber-500/40 bg-amber-500/10 px-2.5 py-1.5 text-xs font-medium text-amber-200 transition hover:bg-amber-500/20 disabled:opacity-50"
                        >
                          <RotateCcw className="h-3 w-3" />
                          Request Changes
                        </button>
                      </div>
                    </div>
                  )}

                {actionError && (
                  <div className="flex items-center gap-2 rounded-md border border-rose-500/30 bg-rose-500/10 px-3 py-1.5 text-xs text-rose-200">
                    <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
                    <span>{actionError}</span>
                  </div>
                )}
              </div>

              {/* Scrollable Document Body + Approval Log + Collapsible Inline Discussion */}
              <div className="min-h-0 flex-1 overflow-y-auto px-6 py-5 space-y-6">
                {detailLoading && !detail ? (
                  <div className="flex items-center gap-2 py-6 text-xs text-zinc-500">
                    <Loader2 className="h-4 w-4 animate-spin" />
                    Loading document...
                  </div>
                ) : displayedContentMd.trim().length > 0 ? (
                  <article className="max-w-3xl rounded-xl border border-zinc-800/80 bg-zinc-900/25 p-5">
                    <MarkdownText
                      text={displayedContentMd}
                      className="text-zinc-200"
                    />
                  </article>
                ) : (
                  <div className="max-w-3xl rounded-xl border border-dashed border-zinc-800 bg-zinc-900/20 p-6 text-center text-xs text-zinc-500">
                    This artifact has no Markdown content yet.
                  </div>
                )}

                {/* Recorded Approvals History */}
                {detail &&
                  detail.id === activeArtifact.id &&
                  detail.approvals.length > 0 && (
                    <div className="max-w-3xl space-y-2">
                      <div className="text-[11px] font-medium uppercase tracking-wider text-zinc-500">
                        Review Sign-Offs ({detail.approvals.length})
                      </div>
                      <div className="divide-y divide-zinc-800/70 rounded-lg border border-zinc-800/80 bg-zinc-900/25">
                        {detail.approvals.map((ap) => {
                          const reviewer =
                            principalLabelById.get(ap.principal_id) ??
                            ap.principal_id;
                          return (
                            <div
                              key={ap.id}
                              className="flex flex-wrap items-start justify-between gap-2 px-3.5 py-2.5 text-xs"
                            >
                              <div className="space-y-0.5">
                                <div className="flex items-center gap-2">
                                  <span
                                    className={`inline-flex items-center gap-1 rounded border px-1.5 py-0.2 text-[10px] font-medium ${
                                      ap.verdict === "approved"
                                        ? "border-emerald-500/40 bg-emerald-500/15 text-emerald-300"
                                        : ap.verdict === "changes_requested"
                                          ? "border-amber-500/40 bg-amber-500/15 text-amber-300"
                                          : "border-rose-500/40 bg-rose-500/15 text-rose-300"
                                    }`}
                                  >
                                    {ap.verdict === "approved" && (
                                      <CheckCircle2 className="h-2.5 w-2.5" />
                                    )}
                                    {ap.verdict.replace(/_/g, " ")}
                                  </span>
                                  <span className="font-mono text-[11px] text-zinc-300">
                                    {reviewer}
                                  </span>
                                </div>
                                {ap.note && (
                                  <p className="text-[11px] text-zinc-400">
                                    {ap.note}
                                  </p>
                                )}
                              </div>
                              <span className="text-[10px] text-zinc-500 tabular-nums">
                                {formatRelativeTime(ap.created_at_ms)}
                              </span>
                            </div>
                          );
                        })}
                      </div>
                    </div>
                  )}

                {/* Collapsible Inline Discussion */}
                <div className="max-w-3xl overflow-hidden rounded-lg border border-zinc-800/80 bg-zinc-900/20">
                  <button
                    type="button"
                    onClick={() => setDiscussionOpen((o) => !o)}
                    className="flex w-full items-center justify-between px-4 py-2.5 text-left transition hover:bg-zinc-900/50"
                  >
                    <span className="inline-flex items-center gap-2 text-xs font-medium text-zinc-200">
                      {discussionOpen ? (
                        <ChevronDown className="h-3.5 w-3.5 text-zinc-400" />
                      ) : (
                        <ChevronRight className="h-3.5 w-3.5 text-zinc-400" />
                      )}
                      <MessageSquare className="h-3.5 w-3.5 text-indigo-400" />
                      Inline Discussion ({activeArtifact.code})
                    </span>
                    <span className="text-[11px] text-zinc-500">
                      {discussionOpen ? "Collapse" : "Expand thread"}
                    </span>
                  </button>

                  {discussionOpen && (
                    <div className="border-t border-zinc-800/70 p-3">
                      <EntityChatPanel
                        transport={transport}
                        projectId={projectId}
                        entityKind="artifact"
                        entityId={activeArtifact.id}
                        entityLabel={`Artifact ${activeArtifact.code}`}
                        currentPrincipal={currentPrincipal}
                        agents={agents}
                        liveTick={liveTick}
                        onMessageSent={() => void onRefreshProject()}
                      />
                    </div>
                  )}
                </div>
              </div>
            </>
          )}
        </section>
      </div>

      {/* New Artifact Modal */}
      {createOpen && (
        <div
          className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 px-4 backdrop-blur-xs"
          onClick={() => {
            if (!creating) setCreateOpen(false);
          }}
        >
          <div
            className="w-full max-w-2xl overflow-hidden rounded-xl border border-zinc-800 bg-zinc-950 shadow-2xl"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="flex items-center justify-between border-b border-zinc-800/80 px-5 py-3.5">
              <span className="flex items-center gap-2 text-sm font-medium text-zinc-100">
                <FileText className="h-4 w-4 text-emerald-400" />
                New Artifact (A#)
              </span>
              <button
                type="button"
                onClick={() => setCreateOpen(false)}
                className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <form
              onSubmit={handleCreateArtifact}
              className="max-h-[82dvh] space-y-3 overflow-y-auto p-5"
            >
              {createError && (
                <div className="flex items-center gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
                  <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
                  <span>{createError}</span>
                </div>
              )}

              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">Kind</label>
                  <select
                    value={newKind}
                    onChange={(e) => setNewKind(e.target.value as ArtifactKind)}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value="plan">Plan</option>
                    <option value="report">Report</option>
                    <option value="spec">Spec</option>
                    <option value="review">Review</option>
                    <option value="verification">Verification</option>
                    <option value="diff_summary">Diff Summary</option>
                    <option value="attachment">Attachment</option>
                  </select>
                </div>

                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">Status</label>
                  <select
                    value={newStatus}
                    onChange={(e) =>
                      setNewStatus(e.target.value as ArtifactStatus)
                    }
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value="in_review">In Review</option>
                    <option value="draft">Draft</option>
                    <option value="approved">Approved</option>
                  </select>
                </div>
              </div>

              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">Title</label>
                <input
                  type="text"
                  required
                  autoFocus
                  value={newTitle}
                  onChange={(e) => setNewTitle(e.target.value)}
                  placeholder="e.g. Implementation Plan for Streaming Snapshots"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>

              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  1-Line Summary (optional — auto-derived from Markdown if blank)
                </label>
                <input
                  type="text"
                  value={newSummary}
                  onChange={(e) => setNewSummary(e.target.value)}
                  placeholder="Short executive summary..."
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>

              <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">
                    Link to Task (optional)
                  </label>
                  <select
                    value={newLinkedTaskId}
                    onChange={(e) => {
                      setNewLinkedTaskId(e.target.value);
                      if (e.target.value) setNewLinkedEpicId("");
                    }}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value="">None</option>
                    {tasks
                      .filter((t) => t.deleted_at_ms === null)
                      .map((t) => (
                        <option key={t.id} value={t.id}>
                          #{t.code} {t.title}
                        </option>
                      ))}
                  </select>
                </div>

                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">
                    Link to Epic (optional)
                  </label>
                  <select
                    value={newLinkedEpicId}
                    onChange={(e) => {
                      setNewLinkedEpicId(e.target.value);
                      if (e.target.value) setNewLinkedTaskId("");
                    }}
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value="">None</option>
                    {epics.map((ep) => (
                      <option key={ep.id} value={ep.id}>
                        E{ep.num} {ep.title}
                      </option>
                    ))}
                  </select>
                </div>
              </div>

              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  Repo Path (optional)
                </label>
                <input
                  type="text"
                  value={newRepoPath}
                  onChange={(e) => setNewRepoPath(e.target.value)}
                  placeholder="e.g. docs/plans/snapshot-sync.md"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>

              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  Markdown Content
                </label>
                <textarea
                  rows={9}
                  value={newContentMd}
                  onChange={(e) => setNewContentMd(e.target.value)}
                  placeholder="# Plan&#10;&#10;Write Markdown here (supports headings, code blocks, mermaid diagrams, Q# and A# refs)..."
                  className="w-full resize-y rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>

              <div className="flex justify-end gap-2 pt-1">
                <button
                  type="button"
                  onClick={() => setCreateOpen(false)}
                  className="rounded-lg border border-zinc-800 px-3 py-1.5 text-xs text-zinc-400 hover:text-zinc-200"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={creating || !newTitle.trim()}
                  className="rounded-lg bg-zinc-100 px-3.5 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white disabled:opacity-50"
                >
                  {creating ? "Publishing..." : "Publish Artifact"}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}
    </div>
  );
}
