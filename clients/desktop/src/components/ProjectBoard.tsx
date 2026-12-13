import { useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  Eye,
  EyeOff,
  GitCommitHorizontal,
  GitPullRequest,
  Globe,
  HelpCircle,
  MessageSquare,
  RefreshCw,
  Scale,
  Send,
  Sparkles,
  Turtle,
} from "lucide-react";
import type { DrawerSelection, ProjectView, TaskView } from "../types";
import {
  buildTaskTree,
  formatAgo,
  formatClock,
  presenceMeta,
  priorityStyle,
  sortQuestions,
  statusMeta,
  surenessStyle,
} from "../utils";

interface ProjectBoardProps {
  serverName: string;
  view: ProjectView;
  hideDone: boolean;
  loading: boolean;
  composerInputRef: React.RefObject<HTMLTextAreaElement | null>;
  onToggleHideDone: () => void;
  onRefresh: () => void;
  onOpenDrawer: (sel: DrawerSelection) => void;
  onQuickReply: (
    q: string,
    how: "ask" | "accept" | "reject" | "option",
    n?: number
  ) => Promise<void>;
  onSendMessage: (text: string) => Promise<void>;
}

export function ProjectBoard({
  serverName,
  view,
  hideDone,
  loading,
  composerInputRef,
  onToggleHideDone,
  onRefresh,
  onOpenDrawer,
  onQuickReply,
  onSendMessage,
}: ProjectBoardProps) {
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  const [taskOrder, setTaskOrder] = useState<"newest" | "active" | "oldest">(
    () => {
      const saved = localStorage.getItem("estado.taskOrder");
      return saved === "active" || saved === "oldest" ? saved : "newest";
    }
  );
  const [rightTab, setRightTab] = useState<"messages" | "decisions" | "recent">(
    "messages"
  );
  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);
  const [busyQ, setBusyQ] = useState<string | null>(null);
  const messagesEndRef = useRef<HTMLDivElement | null>(null);

  const changeTaskOrder = (next: "newest" | "active" | "oldest") => {
    setTaskOrder(next);
    localStorage.setItem("estado.taskOrder", next);
  };

  const pres = presenceMeta(view.presence);
  const pct =
    view.counts.total > 0
      ? Math.round((view.counts.done / view.counts.total) * 100)
      : 0;

  const sortedQuestions = useMemo(
    () => sortQuestions(view.questions),
    [view.questions]
  );

  const taskTree = useMemo(() => {
    const isPending = (t: TaskView) =>
      t.status !== "done" && t.status !== "cancelled";
    let nodes = buildTaskTree(view.tasks);
    if (hideDone) {
      nodes = nodes
        .map((n) => ({
          task: n.task,
          children: n.children.filter(isPending),
        }))
        .filter((n) => isPending(n.task) || n.children.length > 0);
    }
    if (taskOrder === "newest") {
      return [...nodes].reverse();
    }
    if (taskOrder === "active") {
      const hasOpen = (n: { task: TaskView; children: TaskView[] }) =>
        isPending(n.task) || n.children.some(isPending);
      const rev = [...nodes].reverse();
      return [...rev.filter(hasOpen), ...rev.filter((n) => !hasOpen(n))];
    }
    return nodes;
  }, [view.tasks, hideDone, taskOrder]);

  const handleQuickReply = async (
    q: string,
    how: "ask" | "accept" | "reject"
  ) => {
    setBusyQ(q);
    try {
      await onQuickReply(q, how);
    } finally {
      setBusyQ(null);
    }
  };

  const handleSend = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const text = draft.trim();
    if (!text || sending) return;
    setSending(true);
    try {
      await onSendMessage(text);
      setDraft("");
      setRightTab("messages");
      setTimeout(
        () => messagesEndRef.current?.scrollIntoView({ behavior: "smooth" }),
        80
      );
    } finally {
      setSending(false);
    }
  };

  const toggleParent = (id: string) =>
    setCollapsed((prev) => ({ ...prev, [id]: !prev[id] }));

  return (
    <div className="flex h-full min-w-0 flex-1 flex-col bg-zinc-950">
      {/* Project Header */}
      <header className="flex shrink-0 flex-wrap items-center justify-between gap-3 border-b border-zinc-800/80 px-5 py-3.5">
        <div className="min-w-0">
          <div className="flex items-center gap-2.5">
            <span className="rounded bg-zinc-800/90 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
              {serverName}
            </span>
            <h1 className="truncate text-base font-semibold tracking-tight text-zinc-100">
              {view.name}
            </h1>
            <span
              className={`inline-flex items-center gap-1.5 rounded-full border px-2 py-0.5 text-[11px] font-medium ${pres.badge}`}
            >
              <span className={`h-1.5 w-1.5 rounded-full ${pres.dot}`} />
              {pres.label}
            </span>
            <span className="font-mono text-[11px] text-zinc-500">
              plan {view.plan.number}
            </span>
          </div>
          {view.about && (
            <p className="mt-1 truncate text-xs text-zinc-400">{view.about}</p>
          )}
        </div>

        <div className="flex items-center gap-3">
          {/* Overall progress */}
          <div className="flex items-center gap-2.5">
            <div className="h-2 w-28 overflow-hidden rounded-full bg-zinc-800">
              <div
                className={`h-full rounded-full transition-all ${
                  pct === 100 ? "bg-emerald-400" : "bg-sky-400"
                }`}
                style={{ width: `${pct}%` }}
              />
            </div>
            <span className="font-mono text-xs text-zinc-300">
              {view.counts.done}/{view.counts.total}
            </span>
          </div>

          <button
            onClick={onToggleHideDone}
            title="Toggle hide completed tasks (h)"
            className={`inline-flex items-center gap-1.5 rounded-md border px-2.5 py-1 text-xs font-medium transition ${
              hideDone
                ? "border-sky-500/40 bg-sky-500/15 text-sky-200"
                : "border-zinc-800 bg-zinc-900 text-zinc-400 hover:text-zinc-100"
            }`}
          >
            {hideDone ? (
              <Eye className="h-3.5 w-3.5" />
            ) : (
              <EyeOff className="h-3.5 w-3.5" />
            )}
            <span>{hideDone ? "Pending only" : "All tasks"}</span>
          </button>

          <button
            onClick={onRefresh}
            title="Refresh view (r)"
            className="rounded-md border border-zinc-800 bg-zinc-900 p-1.5 text-zinc-400 transition hover:text-zinc-100"
          >
            <RefreshCw
              className={`h-3.5 w-3.5 ${loading ? "animate-spin text-sky-400" : ""}`}
            />
          </button>
        </div>
      </header>

      {/* Main Split: Left (Questions + Tasks), Right (Messages + Decisions + Recent) */}
      <div className="flex min-h-0 flex-1 overflow-hidden">
        {/* Left column */}
        <div className="flex min-w-0 flex-1 flex-col overflow-y-auto border-r border-zinc-800/80 p-5">
          {/* Open Questions Band */}
          {sortedQuestions.length > 0 && (
            <section className="mb-6">
              <div className="mb-2.5 flex items-center justify-between">
                <div className="flex items-center gap-2">
                  <HelpCircle className="h-4 w-4 text-amber-400" />
                  <h2 className="text-xs font-semibold tracking-wider text-amber-200 uppercase">
                    Open Questions ({sortedQuestions.length})
                  </h2>
                </div>
                <span className="text-[11px] text-zinc-500">
                  Click any question for full options &amp; context
                </span>
              </div>

              <div className="space-y-2.5">
                {sortedQuestions.map((q) => {
                  const prio = priorityStyle(q.priority);
                  const sureCls = surenessStyle(q.sure);
                  const isBusy = busyQ === q.q;
                  return (
                    <div
                      key={q.q}
                      onClick={() => onOpenDrawer({ kind: "question", q: q.q })}
                      className="group cursor-pointer rounded-xl border border-amber-500/25 bg-amber-500/[0.04] p-3.5 transition hover:border-amber-400/50 hover:bg-amber-500/[0.07]"
                    >
                      <div className="flex items-start justify-between gap-3">
                        <div className="min-w-0 flex-1">
                          <div className="flex flex-wrap items-center gap-2">
                            <span
                              className={`rounded border px-1.5 py-0.5 font-mono text-[10px] font-semibold ${prio.cls}`}
                            >
                              {prio.label}
                            </span>
                            <span className="font-mono text-xs font-semibold text-amber-200">
                              {q.q}
                            </span>
                            {q.task && (
                              <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                                task {q.task}
                              </span>
                            )}
                            {q.recall_pending && (
                              <span className="rounded-full bg-sky-500/20 px-2 py-0.5 text-[10px] font-medium text-sky-300">
                                {q.reply
                                  ? `reply sent (${q.reply.how})`
                                  : "recalled · waiting for agent"}
                              </span>
                            )}
                            <span className="text-[11px] text-zinc-500">
                              {formatAgo(q.asked)}
                            </span>
                          </div>
                          <p className="mt-1.5 text-sm font-medium text-zinc-100">
                            {q.text}
                          </p>
                          {q.pick && (
                            <div className="mt-1.5 flex flex-wrap items-center gap-2 text-xs">
                              <span className="text-zinc-500">Agent pick:</span>
                              <span className="font-medium text-zinc-200">
                                {q.pick}
                              </span>
                              {q.sure !== null && (
                                <span
                                  className={`font-mono font-semibold ${sureCls}`}
                                >
                                  {q.sure}% sure
                                </span>
                              )}
                            </div>
                          )}
                        </div>

                        <div
                          className="flex shrink-0 items-center gap-1.5"
                          onClick={(e) => e.stopPropagation()}
                        >
                          {q.pick && (
                            <button
                              disabled={isBusy}
                              onClick={() => handleQuickReply(q.q, "accept")}
                              className="inline-flex items-center gap-1 rounded-lg bg-emerald-500/15 px-2.5 py-1.5 text-xs font-medium text-emerald-300 ring-1 ring-emerald-500/30 transition hover:bg-emerald-500/25 disabled:opacity-50"
                            >
                              <Check className="h-3.5 w-3.5" />
                              <span>Accept</span>
                            </button>
                          )}
                          <button
                            disabled={isBusy}
                            onClick={() => handleQuickReply(q.q, "ask")}
                            className="rounded-lg bg-zinc-800/90 px-2.5 py-1.5 text-xs font-medium text-zinc-300 ring-1 ring-zinc-700/80 transition hover:bg-zinc-700 hover:text-white disabled:opacity-50"
                          >
                            Ask again
                          </button>
                        </div>
                      </div>
                    </div>
                  );
                })}
              </div>
            </section>
          )}

          {/* Tasks Tree */}
          <section>
            <div className="mb-2.5 flex items-center justify-between gap-2">
              <h2 className="text-xs font-semibold tracking-wider text-zinc-400 uppercase">
                Tasks ({view.tasks.length})
              </h2>
              <div className="flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-900/90 p-0.5 text-[11px]">
                {(
                  [
                    { id: "newest", label: "Newest" },
                    { id: "active", label: "Active" },
                    { id: "oldest", label: "Oldest" },
                  ] as const
                ).map((opt) => (
                  <button
                    key={opt.id}
                    onClick={() => changeTaskOrder(opt.id)}
                    className={`rounded px-2 py-0.5 font-medium transition ${
                      taskOrder === opt.id
                        ? "bg-zinc-800 text-zinc-100"
                        : "text-zinc-500 hover:text-zinc-300"
                    }`}
                  >
                    {opt.label}
                  </button>
                ))}
              </div>
            </div>

            {taskTree.length === 0 ? (
              <div className="rounded-xl border border-dashed border-zinc-800 p-8 text-center text-xs text-zinc-500">
                {hideDone
                  ? "All tasks are completed or cancelled. Press h to show all."
                  : "No tasks logged in the current plan yet."}
              </div>
            ) : (
              <div className="space-y-1.5">
                {taskTree.map(({ task, children }) => {
                  const isCollapsed = !!collapsed[task.id];
                  return (
                    <div
                      key={task.id}
                      className="rounded-xl border border-zinc-800/70 bg-zinc-900/40"
                    >
                      <TaskRow
                        task={task}
                        hasChildren={children.length > 0}
                        collapsed={isCollapsed}
                        onToggle={() => toggleParent(task.id)}
                        onClick={() =>
                          onOpenDrawer({ kind: "task", id: task.id })
                        }
                      />
                      {children.length > 0 && !isCollapsed && (
                        <div className="border-t border-zinc-800/60 bg-zinc-950/40 px-2 py-1">
                          {children.map((child) => (
                            <TaskRow
                              key={child.id}
                              task={child}
                              isChild
                              hasChildren={false}
                              collapsed={false}
                              onToggle={() => {}}
                              onClick={() =>
                                onOpenDrawer({ kind: "task", id: child.id })
                              }
                            />
                          ))}
                        </div>
                      )}
                    </div>
                  );
                })}
              </div>
            )}
          </section>
        </div>

        {/* Right column: Messages / Decisions / Recent + inline composer */}
        <div className="flex w-[390px] shrink-0 flex-col bg-zinc-950/60">
          {/* Tabs */}
          <div className="flex shrink-0 border-b border-zinc-800/80 px-3 pt-2">
            {(
              [
                {
                  id: "messages",
                  label: "Messages",
                  count: view.messages.length,
                  icon: MessageSquare,
                },
                {
                  id: "decisions",
                  label: "Decisions",
                  count: view.decisions.length,
                  icon: Scale,
                },
                {
                  id: "recent",
                  label: "Recent",
                  count: view.recent.length,
                  icon: Clock,
                },
              ] as const
            ).map((tab) => {
              const Icon = tab.icon;
              const active = rightTab === tab.id;
              return (
                <button
                  key={tab.id}
                  onClick={() => setRightTab(tab.id)}
                  className={`flex flex-1 items-center justify-center gap-1.5 border-b-2 pb-2.5 text-xs font-medium transition ${
                    active
                      ? "border-sky-400 text-zinc-100"
                      : "border-transparent text-zinc-500 hover:text-zinc-300"
                  }`}
                >
                  <Icon className="h-3.5 w-3.5" />
                  <span>{tab.label}</span>
                  {tab.count > 0 && (
                    <span className="rounded-full bg-zinc-800 px-1.5 py-0.2 font-mono text-[10px] text-zinc-400">
                      {tab.count}
                    </span>
                  )}
                </button>
              );
            })}
          </div>

          {/* Tab content */}
          <div className="flex-1 overflow-y-auto p-3.5">
            {rightTab === "messages" && (
              <div className="space-y-3">
                {view.messages.length === 0 ? (
                  <div className="rounded-xl border border-dashed border-zinc-800 p-6 text-center text-xs text-zinc-500">
                    No messages yet. Send a focus note, question, or new idea to
                    the agent below.
                  </div>
                ) : (
                  view.messages.map((m) => (
                    <div
                      key={m.m}
                      className="rounded-xl border border-zinc-800/80 bg-zinc-900/60 p-3"
                    >
                      <div className="flex items-center justify-between gap-2 text-[11px]">
                        <div className="flex items-center gap-1.5">
                          <span className="font-mono font-semibold text-sky-300">
                            {m.m}
                          </span>
                          {m.from && (
                            <span className="rounded bg-zinc-800 px-1.5 py-0.5 text-[10px] text-zinc-400">
                              {m.from}
                            </span>
                          )}
                          <span
                            className={`rounded-full px-1.5 py-0.5 text-[10px] ${
                              m.delivered
                                ? "bg-emerald-500/10 text-emerald-300"
                                : "bg-amber-500/15 text-amber-300"
                            }`}
                          >
                            {m.delivered ? "delivered" : "waiting"}
                          </span>
                        </div>
                        <span className="text-zinc-500">{formatClock(m.at)}</span>
                      </div>
                      <p className="mt-1.5 whitespace-pre-wrap text-xs leading-relaxed text-zinc-100">
                        {m.text}
                      </p>
                      {m.replies.length > 0 && (
                        <div className="mt-2.5 space-y-2 border-t border-zinc-800/80 pt-2.5">
                          {m.replies.map((r, i) => (
                            <div
                              key={i}
                              className="rounded-lg bg-zinc-950/80 px-2.5 py-2 text-xs text-zinc-300 ring-1 ring-zinc-800/70"
                            >
                              <div className="mb-0.5 flex items-center justify-between text-[10px] text-zinc-500">
                                <span className="font-medium text-emerald-300">
                                  Agent reply
                                </span>
                                <span>{formatClock(r.at)}</span>
                              </div>
                              <p className="whitespace-pre-wrap leading-relaxed">
                                {r.text}
                              </p>
                            </div>
                          ))}
                        </div>
                      )}
                    </div>
                  ))
                )}
                <div ref={messagesEndRef} />
              </div>
            )}

            {rightTab === "decisions" && (
              <div className="space-y-2">
                {view.decisions.length === 0 ? (
                  <div className="rounded-xl border border-dashed border-zinc-800 p-6 text-center text-xs text-zinc-500">
                    No decisions recorded in this plan yet.
                  </div>
                ) : (
                  [...view.decisions].reverse().map((d) => (
                    <button
                      key={d.d}
                      onClick={() => onOpenDrawer({ kind: "decision", d: d.d })}
                      className="w-full rounded-xl border border-zinc-800/80 bg-zinc-900/50 p-3 text-left transition hover:border-zinc-700 hover:bg-zinc-900"
                    >
                      <div className="flex items-center justify-between gap-2 text-[11px]">
                        <div className="flex items-center gap-1.5">
                          <span className="font-mono font-semibold text-violet-300">
                            {d.d}
                          </span>
                          {d.task && (
                            <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                              task {d.task}
                            </span>
                          )}
                          {d.alts.length > 0 && (
                            <span className="text-[10px] text-zinc-500">
                              {d.alts.length} alt
                              {d.alts.length === 1 ? "" : "s"}
                            </span>
                          )}
                        </div>
                        <span className="text-zinc-500">{formatAgo(d.at)}</span>
                      </div>
                      <p className="mt-1.5 line-clamp-3 text-xs leading-relaxed text-zinc-200">
                        {d.text}
                      </p>
                    </button>
                  ))
                )}
              </div>
            )}

            {rightTab === "recent" && (
              <div className="space-y-1.5">
                {view.recent.length === 0 ? (
                  <div className="rounded-xl border border-dashed border-zinc-800 p-6 text-center text-xs text-zinc-500">
                    No recent events yet.
                  </div>
                ) : (
                  view.recent.map((ev, i) => (
                    <div
                      key={i}
                      onClick={() =>
                        ev.task &&
                        onOpenDrawer({ kind: "task", id: ev.task })
                      }
                      className={`rounded-lg border border-zinc-800/50 bg-zinc-900/40 px-3 py-2 text-xs ${
                        ev.task
                          ? "cursor-pointer transition hover:border-zinc-700 hover:bg-zinc-900"
                          : ""
                      }`}
                    >
                      <div className="flex items-center justify-between gap-2 text-[10px] text-zinc-500">
                        <div className="flex items-center gap-1.5">
                          {ev.task && (
                            <span className="font-mono font-semibold text-zinc-300">
                              {ev.task}
                            </span>
                          )}
                          {ev.reconstructed && (
                            <span className="rounded bg-zinc-800 px-1 py-0.5 text-[9px] text-zinc-400">
                              backfilled
                            </span>
                          )}
                        </div>
                        <span>{formatAgo(ev.at)}</span>
                      </div>
                      <p className="mt-0.5 leading-snug text-zinc-300">
                        {ev.text}
                      </p>
                    </div>
                  ))
                )}
              </div>
            )}
          </div>

          {/* Always-accessible message composer */}
          <form
            onSubmit={handleSend}
            className="shrink-0 border-t border-zinc-800/80 bg-zinc-900/50 p-3"
          >
            {view.presence === "none" && (
              <div className="mb-2 flex items-center gap-1.5 rounded-lg border border-amber-500/25 bg-amber-500/10 px-2.5 py-1.5 text-[11px] text-amber-200">
                <AlertTriangle className="h-3.5 w-3.5 shrink-0 text-amber-400" />
                <span>
                  No agent running — message will be read when a session starts.
                </span>
              </div>
            )}
            <div className="flex items-end gap-2">
              <textarea
                ref={composerInputRef}
                rows={2}
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === "Enter" && !e.shiftKey) {
                    e.preventDefault();
                    void handleSend();
                  }
                }}
                placeholder="Message agent… (Enter to send, Shift+Enter newline)"
                className="flex-1 resize-none rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-500 outline-none transition focus:border-sky-500/70"
              />
              <button
                type="submit"
                disabled={sending || !draft.trim()}
                className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg bg-sky-500 text-zinc-950 transition hover:bg-sky-400 disabled:cursor-not-allowed disabled:opacity-40"
                title="Send message"
              >
                <Send className="h-4 w-4" />
              </button>
            </div>
          </form>
        </div>
      </div>
    </div>
  );
}

interface TaskRowProps {
  task: TaskView;
  isChild?: boolean;
  hasChildren: boolean;
  collapsed: boolean;
  onToggle: () => void;
  onClick: () => void;
}

function TaskRow({
  task,
  isChild = false,
  hasChildren,
  collapsed,
  onToggle,
  onClick,
}: TaskRowProps) {
  const st = statusMeta(task.status);
  const doneLike = task.status === "done" || task.status === "cancelled";

  return (
    <div
      onClick={onClick}
      className={`group flex cursor-pointer items-start gap-2.5 rounded-lg px-3 py-2.5 transition hover:bg-zinc-800/50 ${
        isChild ? "pl-6" : ""
      }`}
    >
      <div className="mt-0.5 flex shrink-0 items-center gap-1">
        {hasChildren ? (
          <button
            onClick={(e) => {
              e.stopPropagation();
              onToggle();
            }}
            className="rounded p-0.5 text-zinc-500 hover:bg-zinc-800 hover:text-zinc-200"
          >
            {collapsed ? (
              <ChevronRight className="h-3.5 w-3.5" />
            ) : (
              <ChevronDown className="h-3.5 w-3.5" />
            )}
          </button>
        ) : (
          <span className="inline-block w-4" />
        )}
        <span className={`h-2 w-2 rounded-full ${st.dot}`} title={st.label} />
      </div>

      <div className="min-w-0 flex-1">
        <div className="flex flex-wrap items-center gap-2">
          <span className="font-mono text-xs font-semibold text-zinc-400">
            {task.id}
          </span>
          <span
            className={`text-[13px] font-medium ${
              doneLike ? "text-zinc-400" : "text-zinc-100"
            }`}
          >
            {task.title}
          </span>
          {task.ready_to_resume && (
            <span className="inline-flex items-center gap-1 rounded-full bg-emerald-500/15 px-2 py-0.5 text-[10px] font-medium text-emerald-300 ring-1 ring-emerald-500/30">
              <Sparkles className="h-2.5 w-2.5" />
              ready to resume
            </span>
          )}
          {task.status === "stalled" && !task.ready_to_resume && task.stall && (
            <span className="rounded-full bg-amber-500/15 px-2 py-0.5 text-[10px] font-medium text-amber-300">
              {task.stall.question
                ? `waiting on ${task.stall.question}`
                : task.stall.reason}
            </span>
          )}
        </div>

        {(task.msg || task.slow) && (
          <div className="mt-1 space-y-0.5 text-xs">
            {task.msg && (
              <p className="truncate text-zinc-400">{task.msg}</p>
            )}
            {task.slow && (
              <p className="flex items-center gap-1 text-amber-300/90">
                <Turtle className="h-3.5 w-3.5 shrink-0" />
                <span className="truncate">{task.slow}</span>
              </p>
            )}
          </div>
        )}
      </div>

      {/* Right badges: pct, git delivery, age */}
      <div className="flex shrink-0 items-center gap-2 pt-0.5">
        {task.pct !== null && task.status !== "done" && (
          <div className="flex items-center gap-1.5">
            <div className="h-1.5 w-12 overflow-hidden rounded-full bg-zinc-800">
              <div
                className="h-full rounded-full bg-sky-400"
                style={{ width: `${task.pct}%` }}
              />
            </div>
            <span className="font-mono text-[11px] text-zinc-400">
              {task.pct}%
            </span>
          </div>
        )}

        {task.commits.length > 0 && (
          <span
            className="inline-flex items-center gap-0.5 rounded bg-zinc-800/90 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300"
            title={`Commits: ${task.commits.join(", ")}`}
          >
            <GitCommitHorizontal className="h-3 w-3 text-emerald-400" />
            {task.commits[task.commits.length - 1]}
          </span>
        )}

        {task.pushed && (
          <span
            className="inline-flex items-center gap-0.5 rounded bg-zinc-800/90 px-1.5 py-0.5 font-mono text-[10px] text-sky-300"
            title={`Pushed to ${task.pushed}`}
          >
            <Globe className="h-3 w-3" />
          </span>
        )}

        {task.pr && (
          <span className="inline-flex items-center gap-0.5 rounded bg-violet-500/15 px-1.5 py-0.5 font-mono text-[10px] text-violet-300">
            <GitPullRequest className="h-3 w-3" />#{task.pr.replace(/^#/, "")}
          </span>
        )}

        {task.status === "done" && (
          <span className="inline-flex items-center gap-1 text-[11px] text-zinc-500">
            <CheckCircle2 className="h-3.5 w-3.5 text-emerald-500/80" />
            {formatAgo(task.updated)}
          </span>
        )}
      </div>
    </div>
  );
}
