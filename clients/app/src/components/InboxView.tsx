import { useEffect, useState } from "react";
import {
  AlertTriangle,
  AtSign,
  Bell,
  Check,
  CheckCheck,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  FileText,
  HelpCircle,
  MessageSquare,
  Plus,
  Server,
  ShieldAlert,
  ShieldCheck,
  ThumbsUp,
  X,
  XCircle,
} from "lucide-react";
import { useBackHandler } from "../lib/backStack";
import {
  isBrowserNotificationPromptable,
  requestBrowserNotificationPermission,
} from "../lib/notify";
import { categorizeInbox } from "../lib/inboxCategories";
import { resolveInboxThreadRoomHint } from "../lib/inboxNav";
import {
  DEFAULT_QUESTION_PRIORITY,
  QUESTION_PRIORITY_OPTIONS,
  compareQuestionsByUrgency,
  isBlockingQuestion,
} from "../lib/questionUrgency";
import { formatRelativeTime } from "../lib/workflow";
import type { EstadoTransport } from "../transport/types";
import { EntityChatPanel } from "./EntityChatPanel";
import { MarkdownText } from "./MarkdownText";
import { VoiceMicButton } from "./VoiceMicButton";
import type {
  AgentRosterEntry,
  ApprovalVerdict,
  CalmInboxResponse,
  EntityKind,
  InboxItem,
  PickHistoryEntry,
  Principal,
  Question,
} from "../types/estado";

interface InboxViewProps {
  transport: EstadoTransport;
  projectId: string;
  inbox: CalmInboxResponse;
  questions: Question[];
  currentPrincipal: Principal;
  agents: AgentRosterEntry[];
  liveTick?: number;
  onRefresh: () => Promise<void>;
  onOpenThread?: (
    threadId: string,
    projectId?: string,
    roomSlugOrId?: string | null,
    serverId?: string,
  ) => void;
  onOpenTask?: (taskId: string, projectId?: string, serverId?: string) => void;
  onOpenArtifact?: (
    artifactRef: string,
    projectId?: string,
    serverId?: string,
  ) => void;
  focusQuestionNum?: number | null;
  onFocusQuestionHandled?: () => void;
}

function payloadStr(item: InboxItem, key: string): string | null {
  const val = item.payload?.[key];
  return typeof val === "string" && val.trim().length > 0 ? val : null;
}

function payloadNum(item: InboxItem, key: string): number | null {
  const val = item.payload?.[key];
  return typeof val === "number" ? val : null;
}

const PRIORITY_STYLE: Record<number, { label: string; cls: string }> = {
  0: {
    label: "P0",
    cls: "border-rose-500/40 bg-rose-500/15 text-rose-300",
  },
  1: {
    label: "P1",
    cls: "border-amber-500/40 bg-amber-500/15 text-amber-300",
  },
  2: {
    label: "P2",
    cls: "border-sky-500/30 bg-sky-500/10 text-sky-300",
  },
  3: {
    label: "P3",
    cls: "border-zinc-700 bg-zinc-900 text-zinc-400",
  },
};

function renderPriorityBadge(priority: number) {
  const p = Math.min(3, Math.max(0, Math.round(priority)));
  const style = PRIORITY_STYLE[p] ?? PRIORITY_STYLE[2];
  return (
    <span
      className={`shrink-0 rounded border px-1.5 py-0.5 font-mono text-[10px] font-medium ${style.cls}`}
    >
      {style.label}
    </span>
  );
}

export function InboxView({
  transport,
  projectId,
  inbox,
  questions,
  currentPrincipal,
  agents,
  liveTick = 0,
  onRefresh,
  onOpenThread,
  onOpenTask,
  onOpenArtifact,
  focusQuestionNum = null,
  onFocusQuestionHandled,
}: InboxViewProps) {
  const [selectedQuestion, setSelectedQuestion] = useState<{
    qId: string;
    projectId: string;
    inboxItem: InboxItem | null;
  } | null>(null);
  const [backgroundOpen, setBackgroundOpen] = useState(false);
  const [busyId, setBusyId] = useState<string | null>(null);
  const [replyDrafts, setReplyDrafts] = useState<Record<string, string>>({});
  const [approvalNotes, setApprovalNotes] = useState<Record<string, string>>({});
  const [pickHistoryByQ, setPickHistoryByQ] = useState<
    Record<string, PickHistoryEntry[]>
  >({});
  const [expandedPicks, setExpandedPicks] = useState<Record<string, boolean>>(
    {},
  );
  const [error, setError] = useState<string | null>(null);

  // Ask Question inline form state
  const [showAskForm, setShowAskForm] = useState(false);
  const [qTitle, setQTitle] = useState("");
  const [qWhy, setQWhy] = useState("");
  const [qBody, setQBody] = useState("");
  const [qPriority, setQPriority] = useState(DEFAULT_QUESTION_PRIORITY);
  const [qPickText, setQPickText] = useState("");
  const [qPickSure, setQPickSure] = useState(75);
  const [asking, setAsking] = useState(false);
  const [canPromptNotif, setCanPromptNotif] = useState(() =>
    isBrowserNotificationPromptable(),
  );

  useBackHandler(showAskForm, () => setShowAskForm(false));
  useBackHandler(selectedQuestion !== null, () => setSelectedQuestion(null));

  useEffect(() => {
    if (!focusQuestionNum) return;
    const code = `Q${focusQuestionNum}`;
    const matchedQ = questions.find((q) => q.num === focusQuestionNum) ?? null;
    const matchedInbox =
      inbox.blocking.find(
        (item) =>
          (item.kind === "question.asked" || item.entity_kind === "question") &&
          ((matchedQ &&
            (payloadStr(item, "question_id") === matchedQ.id ||
              item.entity_id === matchedQ.id)) ||
            payloadStr(item, "code") === code),
      ) ?? null;
    if (matchedQ) {
      setSelectedQuestion({
        qId: matchedQ.id,
        projectId: matchedQ.project_id || projectId,
        inboxItem: matchedInbox,
      });
    } else if (matchedInbox) {
      const qId =
        payloadStr(matchedInbox, "question_id") ??
        matchedInbox.entity_id ??
        matchedInbox.id;
      setSelectedQuestion({
        qId,
        projectId: matchedInbox.project_id || projectId,
        inboxItem: matchedInbox,
      });
    }
    onFocusQuestionHandled?.();
  }, [focusQuestionNum, questions, inbox.blocking, projectId, onFocusQuestionHandled]);

  const handleAskQuestion = async (e: React.FormEvent) => {
    e.preventDefault();
    const title = qTitle.trim();
    if (!projectId || !title) return;
    setAsking(true);
    setError(null);
    try {
      const pickTrim = qPickText.trim();
      await transport.askQuestion(projectId, {
        title,
        why: qWhy.trim() || undefined,
        body: qBody.trim() || undefined,
        priority: qPriority,
        pick: pickTrim
          ? [pickTrim, Math.min(100, Math.max(0, Math.round(qPickSure)))]
          : null,
      });
      setQTitle("");
      setQWhy("");
      setQBody("");
      setQPriority(DEFAULT_QUESTION_PRIORITY);
      setQPickText("");
      setQPickSure(75);
      setShowAskForm(false);
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to ask question");
    } finally {
      setAsking(false);
    }
  };

  const runAction = async (id: string, fn: () => Promise<void>) => {
    setBusyId(id);
    setError(null);
    try {
      await fn();
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Action failed");
    } finally {
      setBusyId(null);
    }
  };

  const togglePickHistory = async (qId: string, itemProjectId: string) => {
    const next = !expandedPicks[qId];
    setExpandedPicks((prev) => ({ ...prev, [qId]: next }));
    if (next && !pickHistoryByQ[qId]) {
      try {
        const list = await transport.listPickHistory(itemProjectId, qId);
        setPickHistoryByQ((prev) => ({ ...prev, [qId]: list }));
      } catch {
        // ignore
      }
    }
  };

  const handleApproval = (
    item: InboxItem,
    entityKind: EntityKind,
    entityId: string,
    verdict: ApprovalVerdict,
  ) => {
    void runAction(item.id, async () => {
      await transport.recordApproval(
        item.project_id || projectId,
        entityKind,
        entityId,
        verdict,
        approvalNotes[item.id]?.trim() || undefined,
      );
      await transport.ackInboxItem(item.id, item.server_id);
    });
  };

  const renderServerBadge = (item: InboxItem) => {
    if (!item.server_name) return null;
    return (
      <span className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-900 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
        <Server className="h-2.5 w-2.5 text-zinc-500" />
        {item.server_name}
      </span>
    );
  };

  const renderBlockingItem = (item: InboxItem) => {
    const busy = busyId === item.id;

    // 1. Agent Awaiting Approval owner alert (77.7 / 78.5)
    if (item.kind === "agent.awaiting_approval") {
      const agentHandle =
        payloadStr(item, "agent_handle") ?? "agent";
      const summary =
        payloadStr(item, "summary") ??
        "Agent paused waiting for terminal or tool permission approval.";
      const source = payloadStr(item, "source");
      const sinceMs = payloadNum(item, "since_ms") ?? item.created_at_ms;
      const taskId = payloadStr(item, "current_task_id");

      return (
        <div
          key={item.id}
          className="relative border-l-2 border-l-amber-400 bg-amber-500/[0.04] px-4 py-3.5 transition hover:bg-amber-500/[0.06]"
        >
          <div className="flex flex-wrap items-start justify-between gap-2">
            <div className="flex items-center gap-2">
              <span className="inline-flex items-center gap-1.5 rounded-full border border-amber-400/40 bg-amber-500/15 px-2 py-0.5 text-[11px] font-medium text-amber-200">
                <span className="h-1.5 w-1.5 rounded-full bg-amber-400 animate-approval-pulse" />
                Awaiting Approval
              </span>
              <span className="font-mono text-xs font-medium text-zinc-100">
                @{agentHandle}
              </span>
              {source && (
                <span className="rounded border border-zinc-800 bg-zinc-900 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                  {source}
                </span>
              )}
              {renderServerBadge(item)}
            </div>
            <div className="flex items-center gap-2 text-[11px] text-zinc-500">
              <span className="inline-flex items-center gap-1 tabular-nums">
                <Clock className="h-3 w-3 text-amber-400/80" />
                waiting {formatRelativeTime(sinceMs)}
              </span>
            </div>
          </div>

          <div className="mt-2 rounded-md border border-amber-500/25 bg-zinc-950/90 px-3 py-2 font-mono text-xs text-amber-100">
            {summary}
          </div>

          <div className="mt-2.5 flex flex-wrap items-center justify-between gap-2">
            <span className="text-[11px] text-zinc-400">
              Approve or deny directly in the agent&apos;s local terminal/tool prompt; this alert auto-clears once the agent resumes.
            </span>
            <div className="flex items-center gap-2">
              {taskId && onOpenTask && (
                <button
                  type="button"
                  onClick={() =>
                    onOpenTask(taskId, item.project_id || undefined, item.server_id)
                  }
                  className="rounded-md border border-zinc-800 px-2 py-1 text-[11px] text-zinc-300 hover:bg-zinc-900"
                >
                  Inspect Task
                </button>
              )}
              <button
                type="button"
                disabled={busy}
                onClick={() =>
                  void runAction(item.id, () =>
                    transport.ackInboxItem(item.id, item.server_id),
                  )
                }
                className="inline-flex items-center gap-1 rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1 text-[11px] text-zinc-200 hover:bg-zinc-800 disabled:opacity-50"
              >
                <Check className="h-3 w-3" />
                Dismiss
              </button>
            </div>
          </div>
        </div>
      );
    }

    // 2. Blocking Question (Q#) — compact scannable row; click to open full detail drawer
    if (item.kind === "question.asked" || item.entity_kind === "question") {
      const qId =
        payloadStr(item, "question_id") ?? item.entity_id ?? item.id;
      const liveQ = questions.find((q) => q.id === qId);
      const code =
        payloadStr(item, "code") ?? (liveQ ? `Q${liveQ.num}` : "Q#");
      const title =
        liveQ?.title ?? payloadStr(item, "title") ?? "Blocking question";
      const currentPick =
        liveQ?.current_pick ?? payloadStr(item, "current_pick");
      const pickSure =
        liveQ?.current_pick_sure ?? payloadNum(item, "current_pick_sure");
      const askedBy = payloadStr(item, "asked_by_handle");
      const priority = liveQ?.priority ?? payloadNum(item, "priority") ?? 2;
      const isResolved =
        liveQ?.state === "answered" || liveQ?.state === "retired";
      const isSelected = selectedQuestion?.qId === qId;

      return (
        <button
          key={item.id}
          type="button"
          onClick={() =>
            setSelectedQuestion({
              qId,
              projectId: item.project_id || projectId,
              inboxItem: item,
            })
          }
          className={`flex w-full items-center justify-between gap-3 border-l-2 ${
            isResolved ? "border-l-emerald-500/80" : "border-l-rose-500/80"
          } px-4 py-2.5 text-left transition ${
            isSelected
              ? isResolved
                ? "bg-emerald-500/10"
                : "bg-rose-500/10"
              : "hover:bg-zinc-900/50 active:bg-zinc-900/70"
          }`}
        >
          <div className="flex min-w-0 flex-1 items-center gap-2">
            {renderPriorityBadge(priority)}
            <span
              className={`inline-flex shrink-0 items-center gap-1 rounded border px-1.5 py-0.5 font-mono text-[11px] font-medium ${
                isResolved
                  ? "border-emerald-500/35 bg-emerald-500/10 text-emerald-300"
                  : "border-rose-500/30 bg-rose-500/10 text-rose-300"
              }`}
            >
              {isResolved ? (
                <CheckCircle2 className="h-3 w-3" />
              ) : (
                <HelpCircle className="h-3 w-3" />
              )}
              {code}
            </span>
            {isResolved && (
              <span className="inline-flex shrink-0 items-center gap-1 rounded border border-emerald-500/40 bg-emerald-500/15 px-1.5 py-0.5 text-[10px] font-medium text-emerald-300">
                Resolved
              </span>
            )}
            <span className="truncate text-xs font-medium text-zinc-100">
              {title}
            </span>
            {askedBy && (
              <span className="hidden shrink-0 font-mono text-[11px] text-zinc-500 sm:inline">
                @{askedBy}
              </span>
            )}
            {renderServerBadge(item)}
          </div>
          <div className="flex shrink-0 items-center gap-2">
            {currentPick && (
              <span className="hidden rounded border border-emerald-500/25 bg-emerald-500/10 px-1.5 py-0.5 font-mono text-[10px] text-emerald-300 tabular-nums sm:inline">
                Pick {pickSure ?? 50}%
              </span>
            )}
            <span className="text-[11px] text-zinc-500 tabular-nums">
              {formatRelativeTime(item.created_at_ms)}
            </span>
            <ChevronRight className="h-3.5 w-3.5 text-zinc-600" />
          </div>
        </button>
      );
    }

    // 3. Human Approval Request (Harness Gate sign-off)
    if (item.kind === "approval.requested" && item.entity_kind && item.entity_id) {
      const code = payloadStr(item, "code") ?? item.entity_id;
      const title = payloadStr(item, "title") ?? "Human sign-off required";
      const note = payloadStr(item, "note");
      const commitSha = payloadStr(item, "commit_sha");
      const reviewer = payloadStr(item, "reviewer_handle");

      return (
        <div
          key={item.id}
          className="border-l-2 border-l-violet-400 px-4 py-3.5 transition hover:bg-zinc-900/40"
        >
          <div className="flex flex-wrap items-start justify-between gap-2">
            <div className="flex items-center gap-2">
              <span className="inline-flex items-center gap-1 rounded border border-violet-500/30 bg-violet-500/10 px-1.5 py-0.5 text-[11px] font-medium text-violet-300">
                <ShieldCheck className="h-3 w-3" />
                Human Approval Gate
              </span>
              <span className="font-mono text-xs text-zinc-300">#{code}</span>
              {commitSha && (
                <span className="font-mono text-[10px] text-zinc-500">
                  @{commitSha.slice(0, 7)}
                </span>
              )}
              {renderServerBadge(item)}
            </div>
            <span className="text-[11px] text-zinc-500 tabular-nums">
              {formatRelativeTime(item.created_at_ms)}
            </span>
          </div>

          <div className="mt-1.5 text-xs font-medium text-zinc-100">
            {title}
          </div>
          {(note || reviewer) && (
            <div className="mt-1 space-y-1 text-[11px] text-zinc-400">
              {reviewer && (
                <span className="font-mono text-zinc-300">@{reviewer}</span>
              )}
              {note && <MarkdownText text={note} compact className="text-zinc-400" />}
            </div>
          )}

          <div className="mt-2.5 flex flex-wrap items-center gap-2">
            <input
              type="text"
              value={approvalNotes[item.id] ?? ""}
              onChange={(e) =>
                setApprovalNotes((prev) => ({
                  ...prev,
                  [item.id]: e.target.value,
                }))
              }
              placeholder="Optional sign-off note..."
              className="min-w-[180px] flex-1 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
            />
            <button
              type="button"
              disabled={busy}
              onClick={() =>
                handleApproval(
                  item,
                  item.entity_kind!,
                  item.entity_id!,
                  "approved",
                )
              }
              className="inline-flex items-center gap-1 rounded-md bg-emerald-500 px-2.5 py-1.5 text-xs font-medium text-zinc-950 hover:bg-emerald-400 disabled:opacity-50"
            >
              <Check className="h-3.5 w-3.5" />
              Approve
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() =>
                handleApproval(
                  item,
                  item.entity_kind!,
                  item.entity_id!,
                  "changes_requested",
                )
              }
              className="inline-flex items-center gap-1 rounded-md border border-amber-500/40 bg-amber-500/10 px-2.5 py-1.5 text-xs font-medium text-amber-200 hover:bg-amber-500/20 disabled:opacity-50"
            >
              Changes
            </button>
            <button
              type="button"
              disabled={busy}
              onClick={() =>
                handleApproval(
                  item,
                  item.entity_kind!,
                  item.entity_id!,
                  "rejected",
                )
              }
              className="inline-flex items-center gap-1 rounded-md border border-rose-500/40 bg-rose-500/10 px-2 py-1.5 text-xs text-rose-200 hover:bg-rose-500/20 disabled:opacity-50"
            >
              <XCircle className="h-3.5 w-3.5" />
            </button>
          </div>
        </div>
      );
    }

    // 4. Generic blocking item (e.g. direct @mention)
    const author = payloadStr(item, "author_handle");
    const body =
      payloadStr(item, "body") ??
      payloadStr(item, "title") ??
      payloadStr(item, "summary") ??
      item.kind;

    return (
      <div
        key={item.id}
        className="border-l-2 border-l-rose-500/70 px-4 py-3 transition hover:bg-zinc-900/40"
      >
        <div className="flex items-start justify-between gap-2">
          <div className="flex items-center gap-2">
            <MessageSquare className="h-3.5 w-3.5 text-rose-400" />
            <span className="text-xs font-medium text-zinc-100">
              {author ? `@${author} mentioned you` : item.kind}
            </span>
            {renderServerBadge(item)}
          </div>
          <span className="text-[11px] text-zinc-500 tabular-nums">
            {formatRelativeTime(item.created_at_ms)}
          </span>
        </div>
        <MarkdownText text={body} className="mt-1 text-zinc-300" />
        <div className="mt-2 flex items-center gap-2">
          {item.thread_id && onOpenThread && (
            <button
              type="button"
              onClick={() =>
                onOpenThread(
                  item.thread_id!,
                  item.project_id || undefined,
                  resolveInboxThreadRoomHint(item),
                  item.server_id,
                )
              }
              className="rounded-md border border-zinc-800 px-2 py-1 text-[11px] text-zinc-300 hover:bg-zinc-900"
            >
              Open Thread
            </button>
          )}
          <button
            type="button"
            disabled={busy}
            onClick={() =>
              void runAction(item.id, () =>
                transport.ackInboxItem(item.id, item.server_id),
              )
            }
            className="rounded-md border border-zinc-800 px-2 py-1 text-[11px] text-zinc-400 hover:bg-zinc-900 hover:text-zinc-200"
          >
            Ack
          </button>
        </div>
      </div>
    );
  };

  const renderQuietRow = (item: InboxItem) => {
    const busy = busyId === item.id;
    const code = payloadStr(item, "code");
    const author = payloadStr(item, "author_handle");
    const reviewer = payloadStr(item, "reviewer_handle");
    const verdict = payloadStr(item, "verdict");
    const isMention = item.kind === "message.mention";
    const isArtifactItem =
      item.entity_kind === "artifact" ||
      item.kind === "artifact.in_review" ||
      item.kind === "artifact.reviewed";
    const artifactRef = isArtifactItem
      ? code ?? payloadStr(item, "artifact_id") ?? item.entity_id
      : null;
    const mentionWhere = [
      payloadStr(item, "room_slug") ? `#${payloadStr(item, "room_slug")}` : null,
      payloadStr(item, "thread_title"),
    ]
      .filter(Boolean)
      .join(" › ");
    const title = isMention
      ? author
        ? `@${author}${mentionWhere ? ` in ${mentionWhere}` : " mentioned you"}`
        : mentionWhere || "Mentioned you"
      : payloadStr(item, "title") ??
        payloadStr(item, "summary") ??
        payloadStr(item, "thread_title") ??
        item.kind;
    const detail = isArtifactItem
      ? payloadStr(item, "note") ??
        payloadStr(item, "summary") ??
        (reviewer && verdict
          ? `@${reviewer} marked ${verdict.replace(/_/g, " ")}`
          : author
            ? `Published by @${author}`
            : null)
      : payloadStr(item, "detail") ??
        payloadStr(item, "body") ??
        payloadStr(item, "handoff_note");

    const openArtifact =
      artifactRef && onOpenArtifact
        ? () =>
            onOpenArtifact(
              artifactRef,
              item.project_id || undefined,
              item.server_id,
            )
        : undefined;

    return (
      <div
        key={item.id}
        onClick={openArtifact}
        className={`flex items-start justify-between gap-3 px-4 py-2.5 transition hover:bg-zinc-900/40 ${
          openArtifact ? "cursor-pointer" : ""
        }`}
      >
        <div className="min-w-0 flex-1">
          <div className="flex flex-wrap items-center gap-2">
            {code && (
              <span
                className={
                  isArtifactItem
                    ? "inline-flex items-center gap-1 rounded border border-emerald-500/35 bg-emerald-500/10 px-1.5 py-0.2 font-mono text-[10px] font-semibold text-emerald-300"
                    : "font-mono text-[11px] text-zinc-400"
                }
              >
                {isArtifactItem ? (
                  <>
                    <FileText className="h-2.5 w-2.5" />
                    {code}
                  </>
                ) : (
                  `#${code}`
                )}
              </span>
            )}
            <span className="truncate text-xs font-medium text-zinc-200">
              {title}
            </span>
            {isMention ? (
              <span className="rounded border border-sky-500/35 bg-sky-500/10 px-1.5 py-0.5 font-mono text-[10px] text-sky-300">
                @you
              </span>
            ) : item.kind === "artifact.in_review" ? (
              <span className="rounded border border-amber-500/35 bg-amber-500/10 px-1.5 py-0.5 font-mono text-[10px] text-amber-300">
                in review
              </span>
            ) : item.kind === "artifact.reviewed" ? (
              <span className="rounded border border-emerald-500/35 bg-emerald-500/10 px-1.5 py-0.5 font-mono text-[10px] text-emerald-300">
                {verdict ? verdict.replace(/_/g, " ") : "reviewed"}
              </span>
            ) : (
              <span className="rounded border border-zinc-800/80 px-1.5 py-0.5 font-mono text-[10px] text-zinc-500">
                {item.kind}
              </span>
            )}
            {renderServerBadge(item)}
          </div>
          {detail && (
            <MarkdownText text={detail} compact className="mt-0.5 text-zinc-400" />
          )}
        </div>
        <div
          className="flex shrink-0 items-center gap-2"
          onClick={(e) => e.stopPropagation()}
        >
          <span className="text-[11px] text-zinc-500 tabular-nums">
            {formatRelativeTime(item.created_at_ms)}
          </span>
          {openArtifact && (
            <button
              type="button"
              onClick={openArtifact}
              className="rounded-md border border-emerald-500/35 bg-emerald-500/10 px-2 py-1 text-[11px] font-medium text-emerald-300 hover:border-emerald-400/60 hover:bg-emerald-500/20"
            >
              Open
            </button>
          )}
          {item.thread_id && onOpenThread && (
            <button
              type="button"
              onClick={() =>
                onOpenThread(
                  item.thread_id!,
                  item.project_id || undefined,
                  resolveInboxThreadRoomHint(item),
                  item.server_id,
                )
              }
              className="rounded-md border border-zinc-800 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700 hover:bg-zinc-900"
            >
              Open
            </button>
          )}
          <button
            type="button"
            disabled={busy}
            onClick={() =>
              void runAction(item.id, () =>
                transport.ackInboxItem(item.id, item.server_id),
              )
            }
            className="inline-flex items-center gap-1 rounded-md border border-zinc-800 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700 hover:bg-zinc-900 disabled:opacity-50"
          >
            <Check className="h-3 w-3" />
            Ack
          </button>
        </div>
      </div>
    );
  };

  // @mentions are their own category (#147); tiers below exclude them.
  const cats = categorizeInbox(inbox);
  const ackItems = async (items: InboxItem[]) => {
    await Promise.all(items.map((i) => transport.ackInboxItem(i.id, i.server_id)));
  };

  const blockingQuestionIds = new Set(
    inbox.blocking
      .filter((i) => i.kind === "question.asked" || i.entity_kind === "question")
      .map((i) => payloadStr(i, "question_id") ?? i.entity_id ?? ""),
  );
  const extraOpenQuestions = questions
    .filter((q) => q.state === "open" && !blockingQuestionIds.has(q.id))
    .sort(compareQuestionsByUrgency);

  return (
    <div className="flex h-full w-full flex-col overflow-hidden">
      {/* Full-bleed App Header Bar */}
      <div className="flex shrink-0 flex-wrap items-center justify-between gap-3 border-b border-zinc-800/80 px-5 py-3">
        <div>
          <h1 className="text-sm font-medium text-zinc-100">
            Needs You — Calm Inbox
          </h1>
          <p className="mt-0.5 text-xs text-zinc-500">
            Only blocking decisions, owner approval prompts, and ready deliverables interrupt you.
          </p>
        </div>
        <div className="flex flex-wrap items-center gap-2 text-[11px] tabular-nums">
          <span className="rounded-md border border-rose-500/30 bg-rose-500/10 px-2 py-0.5 text-rose-300">
            {cats.blocking.length} blocking
          </span>
          <span className="rounded-md border border-sky-500/30 bg-sky-500/10 px-2 py-0.5 text-sky-300">
            {cats.mentions.length} mentions
          </span>
          <span className="rounded-md border border-zinc-800 bg-zinc-900 px-2 py-0.5 text-zinc-300">
            {cats.readyFyi.length} ready &amp; FYI
          </span>
          <span className="rounded-md border border-zinc-800/80 bg-zinc-950 px-2 py-0.5 text-zinc-500">
            {cats.background.length} background
          </span>
          {canPromptNotif && (
            <button
              type="button"
              onClick={async () => {
                await requestBrowserNotificationPermission();
                setCanPromptNotif(isBrowserNotificationPromptable());
              }}
              className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1 text-xs text-zinc-300 transition hover:border-zinc-700 hover:text-zinc-100"
            >
              <Bell className="h-3.5 w-3.5 text-amber-400" />
              Enable Alerts
            </button>
          )}
          {projectId && (
            <button
              type="button"
              onClick={() => setShowAskForm((v) => !v)}
              className="ml-1 inline-flex items-center gap-1 rounded-md bg-zinc-100 px-2.5 py-1 text-xs font-medium text-zinc-950 transition hover:bg-white"
            >
              <Plus className="h-3.5 w-3.5" />
              Ask Question
            </button>
          )}
        </div>
      </div>

      {showAskForm && projectId && (
        <form
          onSubmit={handleAskQuestion}
          className="mx-5 mt-3 shrink-0 space-y-3 rounded-lg border border-zinc-800 bg-zinc-900/60 p-4"
        >
          <div className="flex items-center justify-between">
            <span className="flex items-center gap-1.5 text-xs font-medium text-zinc-100">
              <HelpCircle className="h-3.5 w-3.5 text-rose-400" />
              Ask Tracked Question (Q#)
            </span>
            <button
              type="button"
              onClick={() => setShowAskForm(false)}
              className="rounded p-0.5 text-zinc-500 hover:text-zinc-200"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
          <div className="grid gap-2.5 md:grid-cols-2">
            <div className="space-y-1">
              <label className="text-[11px] text-zinc-400">Question Title</label>
              <input
                type="text"
                required
                autoFocus
                value={qTitle}
                onChange={(e) => setQTitle(e.target.value)}
                placeholder="What decision is needed?"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
              />
            </div>
            <div className="space-y-1">
              <label className="text-[11px] text-zinc-400">
                Why / Impact (optional)
              </label>
              <input
                type="text"
                value={qWhy}
                onChange={(e) => setQWhy(e.target.value)}
                placeholder="What does this unblock or affect?"
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
              />
            </div>
          </div>
          <div className="space-y-1">
            <label className="text-[11px] text-zinc-400">
              Context / Options (optional)
            </label>
            <textarea
              rows={2}
              value={qBody}
              onChange={(e) => setQBody(e.target.value)}
              placeholder="Background context, trade-offs, or options..."
              className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
            />
          </div>
          <div className="grid gap-2.5 md:grid-cols-12">
            <div className="space-y-1 md:col-span-5">
              <label className="text-[11px] text-zinc-400">
                Initial Pick (optional)
              </label>
              <input
                type="text"
                value={qPickText}
                onChange={(e) => setQPickText(e.target.value)}
                placeholder="Your recommended default..."
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
              />
            </div>
            <div className="space-y-1 md:col-span-3">
              <label className="text-[11px] text-zinc-400">
                Confidence ({qPickSure}% sure)
              </label>
              <input
                type="range"
                min={0}
                max={100}
                step={5}
                disabled={!qPickText.trim()}
                value={qPickSure}
                onChange={(e) => setQPickSure(Number(e.target.value))}
                className="mt-1.5 w-full accent-emerald-400 disabled:opacity-40"
              />
            </div>
            <div className="space-y-1 md:col-span-4">
              <label className="text-[11px] text-zinc-400">Priority</label>
              <select
                value={qPriority}
                onChange={(e) => setQPriority(Number(e.target.value))}
                title="P0 pages the human (Needs You + push). P1-P3 wait quietly."
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 font-mono text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
              >
                {QUESTION_PRIORITY_OPTIONS.map((o) => (
                  <option key={o.value} value={o.value}>
                    {o.label}
                  </option>
                ))}
              </select>
            </div>
          </div>
          <div className="flex justify-end gap-2">
            <button
              type="button"
              onClick={() => setShowAskForm(false)}
              className="rounded-md border border-zinc-800 px-3 py-1.5 text-xs text-zinc-400 hover:text-zinc-200"
            >
              Cancel
            </button>
            <button
              type="submit"
              disabled={asking || !qTitle.trim()}
              className="rounded-md bg-zinc-100 px-3.5 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white disabled:opacity-50"
            >
              {asking ? "Creating..." : "Create Q#"}
            </button>
          </div>
        </form>
      )}

      {error && (
        <div className="mx-5 mt-3 flex shrink-0 items-center gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
          <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
          {error}
        </div>
      )}

      {/* Full-Width 2-Column App Split: Blocking Now (left primary) | Ready & FYI + Background (right secondary) */}
      <div className="grid min-h-0 flex-1 grid-cols-1 gap-4 overflow-y-auto p-5 lg:grid-cols-12">
        <div className="space-y-4 lg:col-span-7 xl:col-span-8">
      {/* TIER 1: BLOCKING NOW */}
      <section className="overflow-hidden rounded-lg border border-zinc-800/90 bg-zinc-900/30">
        <div className="flex items-center justify-between border-b border-zinc-800/80 bg-zinc-900/60 px-4 py-2">
          <div className="flex items-center gap-2 text-xs font-medium text-zinc-100">
            <ShieldAlert className="h-3.5 w-3.5 text-rose-400" />
            Tier 1 · Blocking Now
            <span className="rounded-full bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300 tabular-nums">
              {cats.blocking.length}
            </span>
          </div>
          <span className="text-[11px] text-zinc-500">
            Agents paused until resolved
          </span>
        </div>

        {cats.blocking.length === 0 ? (
          <div className="flex items-center gap-2 px-4 py-6 text-xs text-zinc-500">
            <Check className="h-4 w-4 text-emerald-500" />
            All clear — no agents are blocked waiting on you.
          </div>
        ) : (
          <div className="divide-y divide-zinc-800/80">
            {[...cats.blocking]
              .sort((a, b) => {
                const isQA =
                  a.kind === "question.asked" || a.entity_kind === "question";
                const isQB =
                  b.kind === "question.asked" || b.entity_kind === "question";
                if (isQA && isQB) {
                  const qIdA =
                    payloadStr(a, "question_id") ?? a.entity_id ?? a.id;
                  const qIdB =
                    payloadStr(b, "question_id") ?? b.entity_id ?? b.id;
                  const pA =
                    questions.find((q) => q.id === qIdA)?.priority ??
                    payloadNum(a, "priority") ??
                    2;
                  const pB =
                    questions.find((q) => q.id === qIdB)?.priority ??
                    payloadNum(b, "priority") ??
                    2;
                  if (pA !== pB) return pA - pB;
                }
                return b.created_at_ms - a.created_at_ms;
              })
              .map(renderBlockingItem)}
          </div>
        )}
      </section>

      {/* Open Project Questions not already in Tier 1 Blocking */}
      {extraOpenQuestions.length > 0 && (
        <section className="overflow-hidden rounded-lg border border-zinc-800/90 bg-zinc-900/25">
          <div className="flex items-center justify-between border-b border-zinc-800/80 bg-zinc-900/50 px-4 py-2">
            <div className="flex items-center gap-2 text-xs font-medium text-zinc-200">
              <HelpCircle className="h-3.5 w-3.5 text-indigo-400" />
              Open Project Questions
              <span className="rounded-full bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300 tabular-nums">
                {extraOpenQuestions.length}
              </span>
            </div>
            <span className="text-[11px] text-zinc-500">
              Tracked Q# awaiting resolution
            </span>
          </div>
          <div className="divide-y divide-zinc-800/80">
            {extraOpenQuestions.map((q) => {
              const isSelected = selectedQuestion?.qId === q.id;
              return (
                <button
                  key={q.id}
                  type="button"
                  onClick={() =>
                    setSelectedQuestion({
                      qId: q.id,
                      projectId: q.project_id || projectId,
                      inboxItem: null,
                    })
                  }
                  className={`flex w-full items-center justify-between gap-3 px-4 py-2.5 text-left transition ${
                    isSelected
                      ? "bg-indigo-500/10"
                      : "hover:bg-zinc-900/50 active:bg-zinc-900/70"
                  }`}
                >
                  <div className="flex min-w-0 flex-1 items-center gap-2">
                    {renderPriorityBadge(q.priority)}
                    <span className="inline-flex shrink-0 items-center gap-1 rounded border border-indigo-500/30 bg-indigo-500/10 px-1.5 py-0.5 font-mono text-[11px] font-medium text-indigo-300">
                      Q{q.num}
                    </span>
                    {isBlockingQuestion(q) && (
                      <span className="shrink-0 rounded border border-rose-500/30 bg-rose-500/10 px-1.5 py-0.5 text-[10px] text-rose-300">
                        blocking
                      </span>
                    )}
                    <span className="truncate text-xs font-medium text-zinc-100">
                      {q.title}
                    </span>
                  </div>
                  <div className="flex shrink-0 items-center gap-2">
                    {q.current_pick && (
                      <span className="hidden rounded border border-emerald-500/25 bg-emerald-500/10 px-1.5 py-0.5 font-mono text-[10px] text-emerald-300 tabular-nums sm:inline">
                        Pick {q.current_pick_sure ?? 50}%
                      </span>
                    )}
                    <span className="text-[11px] text-zinc-500 tabular-nums">
                      {formatRelativeTime(q.created_at_ms)}
                    </span>
                    <ChevronRight className="h-3.5 w-3.5 text-zinc-600" />
                  </div>
                </button>
              );
            })}
          </div>
        </section>
      )}
        </div>

        <div className="space-y-4 lg:col-span-5 xl:col-span-4">
      {/* MENTIONS: their own category, not a tier (#147) */}
      <section className="overflow-hidden rounded-lg border border-sky-500/25 bg-zinc-900/20">
        <div className="flex items-center justify-between border-b border-zinc-800/80 bg-zinc-900/50 px-4 py-2">
          <div className="flex items-center gap-2 text-xs font-medium text-zinc-200">
            <AtSign className="h-3.5 w-3.5 text-sky-400" />
            Mentions
            <span className="rounded-full bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400 tabular-nums">
              {cats.mentions.length}
            </span>
          </div>
          {cats.mentions.length > 0 && (
            <button
              type="button"
              disabled={busyId === "ack_all_mentions"}
              onClick={() =>
                void runAction("ack_all_mentions", () => ackItems(cats.mentions))
              }
              className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700 hover:text-zinc-100"
            >
              <CheckCheck className="h-3 w-3 text-sky-400" />
              Mark all read
            </button>
          )}
        </div>

        {cats.mentions.length === 0 ? (
          <div className="px-4 py-4 text-xs text-zinc-500">No unread mentions.</div>
        ) : (
          <div className="divide-y divide-zinc-800/70">
            {cats.mentions.map(renderQuietRow)}
          </div>
        )}
      </section>

      {/* TIER 2: READY & FYI */}
      <section className="overflow-hidden rounded-lg border border-zinc-800/90 bg-zinc-900/20">
        <div className="flex items-center justify-between border-b border-zinc-800/80 bg-zinc-900/50 px-4 py-2">
          <div className="flex items-center gap-2 text-xs font-medium text-zinc-200">
            <Bell className="h-3.5 w-3.5 text-emerald-400" />
            Tier 2 · Ready &amp; FYI
            <span className="rounded-full bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400 tabular-nums">
              {cats.readyFyi.length}
            </span>
          </div>
          {cats.readyFyi.length > 0 && (
            <button
              type="button"
              disabled={busyId === "ack_all_ready"}
              onClick={() =>
                // Per-item acks: a tier-wide ack would also clear unread mentions.
                void runAction("ack_all_ready", () => ackItems(cats.readyFyi))
              }
              className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700 hover:text-zinc-100"
            >
              <CheckCheck className="h-3 w-3 text-emerald-400" />
              Ack All
            </button>
          )}
        </div>

        {cats.readyFyi.length === 0 ? (
          <div className="px-4 py-4 text-xs text-zinc-500">
            No unread deliverables or review updates.
          </div>
        ) : (
          <div className="divide-y divide-zinc-800/70">
            {cats.readyFyi.map(renderQuietRow)}
          </div>
        )}
      </section>

      {/* TIER 3: BACKGROUND (Collapsed by default) */}
      <section className="overflow-hidden rounded-lg border border-zinc-800/70 bg-zinc-950/60">
        <button
          type="button"
          onClick={() => setBackgroundOpen((o) => !o)}
          className="flex w-full items-center justify-between px-4 py-2.5 text-left transition hover:bg-zinc-900/40"
        >
          <div className="flex items-center gap-2 text-xs text-zinc-400">
            {backgroundOpen ? (
              <ChevronDown className="h-3.5 w-3.5" />
            ) : (
              <ChevronRight className="h-3.5 w-3.5" />
            )}
            <span>Tier 3 · Background</span>
            <span className="rounded-full bg-zinc-900 px-1.5 py-0.5 font-mono text-[10px] text-zinc-500 tabular-nums">
              {cats.background.length}
            </span>
          </div>
          <span className="text-[11px] text-zinc-600">
            {backgroundOpen ? "Collapse" : "Quiet patrol digests & logs"}
          </span>
        </button>

        {backgroundOpen && (
          <div className="border-t border-zinc-800/70">
            {cats.background.length === 0 ? (
              <div className="px-4 py-4 text-xs text-zinc-600">
                No background activity.
              </div>
            ) : (
              <div className="divide-y divide-zinc-900">
                {cats.background.map(renderQuietRow)}
              </div>
            )}
          </div>
        )}
      </section>
        </div>
      </div>
      {/* Question Detail Drawer (click any compact question row to inspect, answer, or chat) */}
      {selectedQuestion && (() => {
        const { qId, projectId: qProjectId, inboxItem } = selectedQuestion;
        const liveQ = questions.find((q) => q.id === qId) ?? null;
        const code =
          (inboxItem ? payloadStr(inboxItem, "code") : null) ??
          (liveQ ? `Q${liveQ.num}` : "Q#");
        const title =
          liveQ?.title ??
          (inboxItem ? payloadStr(inboxItem, "title") : null) ??
          "Question";
        const qState = liveQ?.state ?? "open";
        const isResolved = qState === "answered" || qState === "retired";
        const priority =
          liveQ?.priority ??
          (inboxItem ? payloadNum(inboxItem, "priority") : null) ??
          DEFAULT_QUESTION_PRIORITY;
        const isBlocking = !isResolved && isBlockingQuestion({ priority });
        const why =
          liveQ?.why ?? (inboxItem ? payloadStr(inboxItem, "why") : null);
        const qBodyText =
          (liveQ?.body && liveQ.body.trim().length > 0 ? liveQ.body : null) ??
          (inboxItem ? payloadStr(inboxItem, "body") : null);
        const currentPick =
          liveQ?.current_pick ??
          (inboxItem ? payloadStr(inboxItem, "current_pick") : null);
        const pickSure =
          liveQ?.current_pick_sure ??
          (inboxItem ? payloadNum(inboxItem, "current_pick_sure") : null);
        const askedBy = inboxItem ? payloadStr(inboxItem, "asked_by_handle") : null;
        const createdAt =
          liveQ?.created_at_ms ?? inboxItem?.created_at_ms ?? Date.now();
        const busy = busyId === (inboxItem?.id ?? qId) || busyId === qId;
        const draft = replyDrafts[qId] ?? "";
        const picksOpen = Boolean(expandedPicks[qId]);
        const history = pickHistoryByQ[qId] ?? [];

        const submitAnswer = (answerText: string) => {
          const trimmed = answerText.trim();
          if (!trimmed) return;
          if (inboxItem) {
            void runAction(inboxItem.id, async () => {
              await transport.answerQuestion(
                inboxItem.project_id || qProjectId,
                qId,
                trimmed,
              );
              await transport.ackInboxItem(inboxItem.id);
              setReplyDrafts((prev) => ({ ...prev, [qId]: "" }));
              setSelectedQuestion(null);
            });
          } else {
            void runAction(qId, async () => {
              await transport.answerQuestion(qProjectId, qId, trimmed);
              setReplyDrafts((prev) => ({ ...prev, [qId]: "" }));
              setSelectedQuestion(null);
            });
          }
        };

        return (
          <div className="fixed inset-0 z-50 flex justify-end bg-black/60 backdrop-blur-xs">
            <div
              className="hidden flex-1 sm:block"
              onClick={() => setSelectedQuestion(null)}
            />
            <div className="flex h-full w-full flex-col border-l border-zinc-800 bg-zinc-950 shadow-2xl sm:max-w-xl">
              <div className="flex items-center justify-between gap-2 border-b border-zinc-800/90 px-4 py-3">
                <div className="flex min-w-0 flex-wrap items-center gap-2">
                  {renderPriorityBadge(priority)}
                  <span
                    className={`inline-flex items-center gap-1 rounded border px-1.5 py-0.5 font-mono text-[11px] font-medium ${
                      isResolved
                        ? "border-emerald-500/40 bg-emerald-500/15 text-emerald-300"
                        : isBlocking
                          ? "border-rose-500/30 bg-rose-500/10 text-rose-300"
                          : "border-indigo-500/30 bg-indigo-500/10 text-indigo-300"
                    }`}
                  >
                    {isResolved ? (
                      <CheckCircle2 className="h-3 w-3" />
                    ) : (
                      <HelpCircle className="h-3 w-3" />
                    )}
                    {code}
                  </span>
                  {isResolved ? (
                    <span className="inline-flex items-center gap-1 rounded border border-emerald-500/40 bg-emerald-500/15 px-2 py-0.5 text-[10px] font-semibold uppercase tracking-wide text-emerald-200">
                      <CheckCircle2 className="h-3 w-3 text-emerald-400" />
                      {qState === "answered"
                        ? "Resolved · Answered"
                        : "Resolved · Retired"}
                    </span>
                  ) : (
                    <>
                      <span className="rounded border border-zinc-700 bg-zinc-900 px-1.5 py-0.5 text-[10px] font-medium text-zinc-300">
                        Open
                      </span>
                      {isBlocking && (
                        <span className="rounded border border-rose-500/30 bg-rose-500/10 px-1.5 py-0.5 text-[10px] text-rose-300">
                          blocking
                        </span>
                      )}
                    </>
                  )}
                  {askedBy && (
                    <span className="font-mono text-[11px] text-zinc-400">
                      from @{askedBy}
                    </span>
                  )}
                  {inboxItem && renderServerBadge(inboxItem)}
                  <span className="text-[11px] text-zinc-500 tabular-nums">
                    {formatRelativeTime(createdAt)}
                  </span>
                </div>
                <button
                  type="button"
                  onClick={() => setSelectedQuestion(null)}
                  aria-label="Close question detail"
                  className="inline-flex h-8 w-8 shrink-0 items-center justify-center rounded-md text-zinc-400 hover:bg-zinc-900 hover:text-zinc-100"
                >
                  <X className="h-4 w-4" />
                </button>
              </div>

              <div className="min-h-0 flex-1 space-y-4 overflow-y-auto p-4">
                {isResolved && (
                  <div className="rounded-lg border border-emerald-500/40 bg-emerald-500/10 p-3">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <span className="inline-flex items-center gap-1.5 text-[11px] font-semibold uppercase tracking-wider text-emerald-300">
                        <CheckCircle2 className="h-3.5 w-3.5 text-emerald-400" />
                        {qState === "answered"
                          ? "Resolved · Answered"
                          : "Resolved · Retired"}
                      </span>
                      {liveQ?.resolved_at_ms && (
                        <span className="text-[11px] text-emerald-300/75 tabular-nums">
                          {formatRelativeTime(liveQ.resolved_at_ms)}
                        </span>
                      )}
                    </div>
                    {qState === "answered" && liveQ?.answer_summary && (
                      <MarkdownText
                        text={liveQ.answer_summary}
                        compact
                        className="mt-1.5 text-emerald-100"
                      />
                    )}
                    {qState === "retired" && liveQ?.retire_reason && (
                      <MarkdownText
                        text={liveQ.retire_reason}
                        compact
                        className="mt-1.5 text-emerald-100"
                      />
                    )}
                  </div>
                )}

                <div>
                  <h2 className="text-sm font-semibold text-zinc-100">
                    {title}
                  </h2>
                  {why && (
                    <MarkdownText
                      text={why}
                      compact
                      className="mt-2 text-zinc-400"
                    />
                  )}
                  {qBodyText && (
                    <MarkdownText
                      text={qBodyText}
                      compact
                      className="mt-2.5 rounded-md border border-zinc-800/70 bg-zinc-900/40 px-3 py-2.5 text-zinc-300"
                    />
                  )}
                </div>

                {currentPick && (
                  <div className="rounded-lg border border-zinc-800/90 bg-zinc-900/40 p-3">
                    <div className="flex flex-wrap items-center justify-between gap-2">
                      <div className="flex items-center gap-2 text-[11px] text-zinc-400">
                        <span className="font-medium text-zinc-200">
                          Recommended Pick
                        </span>
                        {pickSure !== null && (
                          <span className="inline-flex items-center gap-1.5 font-mono text-[10px] text-emerald-300 tabular-nums">
                            <span className="inline-block h-1.5 w-14 overflow-hidden rounded-full bg-zinc-800">
                              <span
                                className="block h-full bg-emerald-400"
                                style={{
                                  width: `${Math.min(100, Math.max(0, pickSure))}%`,
                                }}
                              />
                            </span>
                            {pickSure}% sure
                          </span>
                        )}
                      </div>
                      <div className="flex items-center gap-2">
                        <button
                          type="button"
                          onClick={() => void togglePickHistory(qId, qProjectId)}
                          className="text-[11px] text-zinc-500 hover:text-zinc-300"
                        >
                          {picksOpen ? "Hide picks" : "Pick history"}
                        </button>
                        {(!liveQ || liveQ.state === "open") && (
                          <button
                            type="button"
                            disabled={busy}
                            onClick={() => submitAnswer(currentPick)}
                            className="inline-flex items-center gap-1 rounded-md bg-emerald-500 px-2.5 py-1 text-[11px] font-medium text-zinc-950 transition hover:bg-emerald-400 disabled:opacity-50"
                          >
                            <ThumbsUp className="h-3 w-3" />
                            Accept Pick
                          </button>
                        )}
                      </div>
                    </div>
                    <MarkdownText
                      text={currentPick}
                      className="mt-1.5 text-zinc-200"
                    />

                    {picksOpen && (
                      <div className="mt-2.5 space-y-1.5 border-t border-zinc-800/80 pt-2">
                        {history.length === 0 ? (
                          <div className="text-[11px] text-zinc-500">
                            No earlier picks recorded.
                          </div>
                        ) : (
                          history.map((h) => (
                            <div
                              key={h.id}
                              className="flex items-start justify-between gap-2 text-[11px] text-zinc-400"
                            >
                              <div>
                                <span className="text-zinc-200">
                                  {h.pick_text}
                                </span>
                                {h.rationale && (
                                  <span className="text-zinc-500">
                                    {" "}
                                    — {h.rationale}
                                  </span>
                                )}
                              </div>
                              <span className="shrink-0 font-mono text-[10px] text-zinc-500 tabular-nums">
                                {h.sure_pct}%
                              </span>
                            </div>
                          ))
                        )}
                      </div>
                    )}
                  </div>
                )}

                {!isResolved && (
                  <form
                    onSubmit={(e) => {
                      e.preventDefault();
                      submitAnswer(draft);
                    }}
                    className="space-y-2 rounded-lg border border-zinc-800/80 bg-zinc-900/25 p-3"
                  >
                    <label className="block text-[11px] font-medium text-zinc-400">
                      Your Answer
                    </label>
                    <div className="flex gap-2">
                      <input
                        type="text"
                        value={draft}
                        onChange={(e) =>
                          setReplyDrafts((prev) => ({
                            ...prev,
                            [qId]: e.target.value,
                          }))
                        }
                        placeholder={`Reply to ${code} with your decision...`}
                        className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                      />
                      <VoiceMicButton
                        compact
                        disabled={busy}
                        title={`Dictate answer for ${code}`}
                        onTranscript={(text) =>
                          setReplyDrafts((prev) => {
                            const cur = prev[qId] ?? "";
                            return {
                              ...prev,
                              [qId]:
                                cur.trim().length > 0
                                  ? `${cur.trimEnd()} ${text}`
                                  : text,
                            };
                          })
                        }
                      />
                      <button
                        type="submit"
                        disabled={busy || !draft.trim()}
                        className="shrink-0 rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 transition hover:bg-white disabled:opacity-40"
                      >
                        Answer
                      </button>
                    </div>
                  </form>
                )}

                <div>
                  <div className="mb-2 flex items-center gap-1.5 text-[11px] font-medium text-zinc-400">
                    <MessageSquare className="h-3.5 w-3.5 text-indigo-400" />
                    Discussion
                  </div>
                  <EntityChatPanel
                    transport={transport}
                    projectId={qProjectId}
                    entityKind="question"
                    entityId={qId}
                    entityLabel={code}
                    currentPrincipal={currentPrincipal}
                    agents={agents}
                    liveTick={liveTick}
                    compact
                    onMessageSent={() => void onRefresh()}
                  />
                </div>
              </div>
            </div>
          </div>
        );
      })()}
    </div>
  );
}
