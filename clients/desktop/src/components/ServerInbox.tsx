import { useMemo, useState } from "react";
import {
  AlertTriangle,
  ArrowUpRight,
  Check,
  HelpCircle,
  Inbox,
  Laptop,
  Menu,
  RefreshCw,
  Server,
} from "lucide-react";
import type {
  DrawerSelection,
  InboxQuestionItem,
  ServerSnapshot,
} from "../types";
import {
  formatAgo,
  pickDeltaMeta,
  presenceMeta,
  priorityStyle,
  surenessStyle,
} from "../utils";

interface ServerInboxProps {
  server: ServerSnapshot;
  refreshing: boolean;
  onOpenSidebar: () => void;
  onRefresh: () => void;
  onJumpToProject: (projectId: string) => void;
  onOpenDrawer: (sel: DrawerSelection) => void;
  onReplyInboxQuestion: (
    projectId: string,
    q: string,
    how: "ask" | "accept" | "reject" | "option",
    n?: number
  ) => Promise<void>;
}

export function ServerInbox({
  server,
  refreshing,
  onOpenSidebar,
  onRefresh,
  onJumpToProject,
  onOpenDrawer,
  onReplyInboxQuestion,
}: ServerInboxProps) {
  const [busyKey, setBusyKey] = useState<string | null>(null);

  const items = useMemo<InboxQuestionItem[]>(() => {
    const out: InboxQuestionItem[] = [];
    for (const p of server.projects) {
      if (!p.questions || p.questions.length === 0) continue;
      for (const q of p.questions) {
        out.push({
          server: server.name,
          projectId: p.id,
          projectName: p.name,
          presence: p.presence,
          question: q,
        });
      }
    }
    return out.sort((a, b) => {
      const pa = a.question.priority ?? 99;
      const pb = b.question.priority ?? 99;
      if (pa !== pb) return pa - pb;
      const ta = Date.parse(a.question.asked) || 0;
      const tb = Date.parse(b.question.asked) || 0;
      if (ta !== tb) return ta - tb;
      return a.question.q.localeCompare(b.question.q, undefined, {
        numeric: true,
      });
    });
  }, [server]);

  const totalCountFromSummaries = useMemo(
    () => server.projects.reduce((acc, p) => acc + p.open_questions, 0),
    [server.projects]
  );

  // Detect older `estado serve` binaries that omit `questions` array on /v1/projects
  const needsServerRestart =
    totalCountFromSummaries > 0 && items.length === 0;

  const urgentCount = useMemo(
    () =>
      items.filter(
        (it) => it.question.priority !== null && it.question.priority <= 1
      ).length,
    [items]
  );

  const handleQuickReply = async (
    projectId: string,
    q: string,
    how: "ask" | "accept"
  ) => {
    const key = `${projectId}:${q}`;
    setBusyKey(key);
    try {
      await onReplyInboxQuestion(projectId, q, how);
    } finally {
      setBusyKey(null);
    }
  };

  return (
    <div className="flex h-full min-w-0 flex-1 flex-col bg-zinc-950">
      {/* Header */}
      <header className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-zinc-800/80 px-3.5 py-2.5 pt-[max(0.625rem,env(safe-area-inset-top))]">
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <button
              onClick={onOpenSidebar}
              aria-label="Open servers menu"
              className="rounded border border-zinc-800 bg-zinc-900 p-1 text-zinc-300 hover:bg-zinc-800 md:hidden"
            >
              <Menu className="h-4 w-4" />
            </button>
            <span className="inline-flex items-center gap-1 rounded bg-zinc-800/90 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300">
              {server.is_local ? (
                <Laptop className="h-3 w-3 text-zinc-400" />
              ) : (
                <Server className="h-3 w-3 text-zinc-400" />
              )}
              {server.name}
            </span>
            <h1 className="flex items-center gap-1.5 text-sm font-semibold tracking-tight text-zinc-100">
              <Inbox className="h-4 w-4 text-amber-400" />
              <span>Server Inbox</span>
            </h1>
            {urgentCount > 0 && (
              <span className="rounded-full border border-rose-500/35 bg-rose-500/15 px-1.5 py-0.2 font-mono text-[10px] font-semibold text-rose-300">
                {urgentCount} urgent
              </span>
            )}
          </div>
          <p className="mt-0.5 text-[11px] text-zinc-500">
            All open questions across {server.projects.length} project
            {server.projects.length === 1 ? "" : "s"} on{" "}
            <span className="font-mono text-zinc-400">{server.name}</span> —
            isolated from other servers.
          </p>
        </div>

        <div className="flex items-center gap-2">
          <span className="font-mono text-[11px] text-zinc-400">
            {totalCountFromSummaries} open
          </span>
          <button
            onClick={onRefresh}
            title="Refresh server (r)"
            className="rounded border border-zinc-800 bg-zinc-900 p-1 text-zinc-400 transition hover:text-zinc-100"
          >
            <RefreshCw
              className={`h-3.5 w-3.5 ${refreshing ? "animate-spin text-sky-400" : ""}`}
            />
          </button>
        </div>
      </header>

      {/* Body */}
      <div className="flex-1 overflow-y-auto p-4">
        {needsServerRestart ? (
          <div className="mx-auto max-w-2xl space-y-3">
            <div className="flex items-start gap-2.5 rounded-xl border border-amber-500/30 bg-amber-500/10 p-3.5 text-xs text-amber-200">
              <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-amber-400" />
              <div>
                <p className="font-medium">
                  Restart <code className="font-mono">estado serve</code> on{" "}
                  <code className="font-mono">{server.name}</code> to triage
                  questions inline here.
                </p>
                <p className="mt-1 text-amber-200/75">
                  The running server is using an older{" "}
                  <code className="font-mono">/v1/projects</code> payload. You
                  can still jump directly to projects with open questions below:
                </p>
              </div>
            </div>
            <div className="divide-y divide-zinc-800/70 overflow-hidden rounded-xl border border-zinc-800 bg-zinc-900/50">
              {server.projects
                .filter((p) => p.open_questions > 0)
                .map((p) => (
                  <button
                    key={p.id}
                    onClick={() => onJumpToProject(p.id)}
                    className="flex w-full items-center justify-between px-3.5 py-2.5 text-left transition hover:bg-zinc-800/60"
                  >
                    <span className="text-xs font-medium text-zinc-100">
                      {p.name}
                    </span>
                    <span className="inline-flex items-center gap-1 rounded bg-amber-500/20 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-amber-300">
                      {p.open_questions}Q
                      <ArrowUpRight className="h-3 w-3" />
                    </span>
                  </button>
                ))}
            </div>
          </div>
        ) : items.length === 0 ? (
          <div className="mx-auto mt-12 max-w-md rounded-2xl border border-dashed border-zinc-800 bg-zinc-900/30 p-8 text-center">
            <div className="mx-auto mb-3 flex h-10 w-10 items-center justify-center rounded-xl bg-emerald-500/10 text-emerald-400 ring-1 ring-emerald-500/25">
              <Check className="h-5 w-5" />
            </div>
            <h2 className="text-sm font-semibold text-zinc-100">
              Inbox zero on {server.name}
            </h2>
            <p className="mt-1.5 text-xs text-zinc-500">
              No agents on this server are waiting on an open question right
              now.
            </p>
          </div>
        ) : (
          <div className="mx-auto max-w-4xl divide-y divide-amber-500/15 overflow-hidden rounded-xl border border-amber-500/25 bg-amber-500/[0.03]">
            {items.map((item) => {
              const { question: q, projectId, projectName, presence } = item;
              const prio = priorityStyle(q.priority);
              const sureCls = surenessStyle(q.sure);
              const pres = presenceMeta(presence);
              const key = `${projectId}:${q.q}`;
              const isBusy = busyKey === key;

              return (
                <div
                  key={key}
                  onClick={() =>
                    onOpenDrawer({
                      kind: "inbox_question",
                      projectId,
                      projectName,
                      q: q.q,
                    })
                  }
                  className="group flex cursor-pointer items-start justify-between gap-3 px-3.5 py-2.5 transition hover:bg-amber-500/[0.07]"
                >
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span
                        className={`rounded border px-1 py-0.2 font-mono text-[10px] font-semibold ${prio.cls}`}
                      >
                        {prio.label}
                      </span>
                      <button
                        onClick={(e) => {
                          e.stopPropagation();
                          onJumpToProject(projectId);
                        }}
                        title={`Open ${projectName}`}
                        className="inline-flex items-center gap-1 rounded bg-zinc-800/90 px-1.5 py-0.2 text-[10px] font-medium text-zinc-200 ring-1 ring-zinc-700/80 transition hover:bg-zinc-700 hover:text-white"
                      >
                        <span
                          className={`h-1.5 w-1.5 rounded-full ${pres.dot}`}
                        />
                        <span>{projectName}</span>
                        <ArrowUpRight className="h-2.5 w-2.5 text-zinc-400" />
                      </button>
                      <span className="font-mono text-[11px] font-semibold text-amber-200">
                        {q.q}
                      </span>
                      {q.task && (
                        <span className="rounded bg-zinc-800/90 px-1 py-0.2 font-mono text-[10px] text-zinc-400">
                          {q.task}
                        </span>
                      )}
                      {q.recall_pending && (
                        <span className="rounded bg-sky-500/20 px-1.5 py-0.2 text-[10px] font-medium text-sky-300">
                          {q.reply ? `sent (${q.reply.how})` : "recalled"}
                        </span>
                      )}
                      <span className="text-[10px] text-zinc-500">
                        {formatAgo(q.asked)}
                      </span>
                    </div>

                    <p className="mt-1 text-xs font-medium text-zinc-100">
                      {q.text}
                    </p>

                    {q.pick && (() => {
                      const delta = pickDeltaMeta(q);
                      return (
                        <div className="mt-1 flex flex-wrap items-center gap-1.5 text-[11px]">
                          <HelpCircle className="h-3 w-3 shrink-0 text-emerald-400/80" />
                          <span className="text-zinc-500">pick:</span>
                          <span className="text-zinc-300">{q.pick}</span>
                          {q.sure !== null && (
                            <span
                              className={`font-mono text-[10px] font-semibold ${sureCls}`}
                            >
                              {q.sure}%
                            </span>
                          )}
                          {delta?.deltaLabel && (
                            <span
                              title={`Confidence updated from ${delta.prevSure}%`}
                              className={`rounded px-1 py-0.2 font-mono text-[9px] font-semibold ${
                                delta.delta > 0
                                  ? "bg-emerald-500/15 text-emerald-300"
                                  : "bg-amber-500/15 text-amber-300"
                              }`}
                            >
                              {delta.deltaLabel}
                            </span>
                          )}
                          {delta?.revised && (
                            <span className="rounded bg-sky-500/15 px-1 py-0.2 text-[9px] font-medium text-sky-300">
                              revised
                            </span>
                          )}
                        </div>
                      );
                    })()}

                    {q.why && (
                      <p className="mt-1 line-clamp-1 text-[11px] text-zinc-500">
                        {q.why}
                      </p>
                    )}
                  </div>

                  <div
                    className="mt-0.5 flex shrink-0 items-center gap-1.5"
                    onClick={(e) => e.stopPropagation()}
                  >
                    {q.pick && (
                      <button
                        disabled={isBusy}
                        onClick={() =>
                          void handleQuickReply(projectId, q.q, "accept")
                        }
                        className="inline-flex items-center gap-1 rounded bg-emerald-500/15 px-2 py-1 text-[11px] font-medium text-emerald-300 ring-1 ring-emerald-500/30 transition hover:bg-emerald-500/25 disabled:opacity-50"
                      >
                        <Check className="h-3 w-3" />
                        <span>Accept</span>
                      </button>
                    )}
                    <button
                      disabled={isBusy}
                      onClick={() =>
                        void handleQuickReply(projectId, q.q, "ask")
                      }
                      className="rounded bg-zinc-800/90 px-2 py-1 text-[11px] font-medium text-zinc-300 ring-1 ring-zinc-700/80 transition hover:bg-zinc-700 hover:text-white disabled:opacity-50"
                    >
                      Ask
                    </button>
                  </div>
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}
