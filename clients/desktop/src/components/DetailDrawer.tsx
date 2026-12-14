import { useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowRightLeft,
  ArrowUpRight,
  Check,
  CheckCircle2,
  Clock,
  FileText,
  GitCommitHorizontal,
  GitPullRequest,
  Globe,
  HelpCircle,
  History,
  Lock,
  MessageCircleReply,
  RotateCcw,
  Scale,
  Timer,
  Turtle,
  X,
  XCircle,
} from "lucide-react";
import type { AppSettings } from "../settings";
import type {
  DrawerSelection,
  ProjectView,
  QuestionView,
} from "../types";
import {
  expectBadge,
  findAgent,
  formatClock,
  formatDurationSecs,
  isEditableTarget,
  liveWorkingSecs,
  messageTarget,
  normalizeHandle,
  priorityStyle,
  statusMeta,
  surenessStyle,
} from "../utils";
import { AgentBadge, EntityComposer, EntityThreadView } from "./EntityThread";

interface DetailDrawerProps {
  view: ProjectView | null;
  inboxView?: ProjectView | null;
  inboxQuestion: {
    projectId: string;
    projectName: string;
    question: QuestionView;
  } | null;
  fetchedAtMs: number;
  nowMs: number;
  settings: AppSettings;
  selection: DrawerSelection;
  onClose: () => void;
  onSelect: (sel: DrawerSelection) => void;
  onJumpToProject?: (projectId: string) => void;
  onReplyQuestion: (
    q: string,
    how: "ask" | "accept" | "reject" | "option",
    n?: number,
    projectIdOverride?: string
  ) => Promise<void>;
  onSendMessage?: (
    text: string,
    target?: string | null,
    projectIdOverride?: string,
    to?: string | null,
    idempotencyKey?: string
  ) => Promise<void>;
  onSetTaskPriority?: (taskId: string, priority: number) => Promise<void>;
  onVoiceError?: (msg: string) => void;
}

export function DetailDrawer({
  view,
  inboxView = null,
  inboxQuestion,
  fetchedAtMs,
  nowMs,
  settings,
  selection,
  onClose,
  onSelect,
  onJumpToProject,
  onReplyQuestion,
  onSendMessage,
  onSetTaskPriority,
  onVoiceError,
}: DetailDrawerProps) {
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const bodyScrollRef = useRef<HTMLDivElement | null>(null);
  const [threadScrollSignal, setThreadScrollSignal] = useState(0);

  const selectionKey = !selection
    ? ""
    : selection.kind === "task"
      ? `task:${selection.id}`
      : selection.kind === "question"
        ? `question:${selection.q}`
        : selection.kind === "decision"
          ? `decision:${selection.d}`
          : `inbox:${selection.projectId}:${selection.q}`;

  useEffect(() => {
    if (bodyScrollRef.current) {
      bodyScrollRef.current.scrollTop = 0;
    }
  }, [selectionKey]);

  const allQuestions = useMemo(
    () => [...(view?.questions ?? []), ...(view?.resolved_questions ?? [])],
    [view]
  );

  const isInboxQuestion = selection?.kind === "inbox_question";
  const questionProjectId = isInboxQuestion
    ? inboxQuestion?.projectId ?? selection.projectId
    : undefined;
  const questionProjectName = isInboxQuestion
    ? inboxQuestion?.projectName ?? selection.projectName
    : undefined;
  const effectiveQuestionView = isInboxQuestion
    ? inboxView && inboxView.id === questionProjectId
      ? inboxView
      : null
    : view;

  const question: QuestionView | null = isInboxQuestion
    ? inboxQuestion?.question ?? null
    : selection?.kind === "question" && view
      ? allQuestions.find((q) => q.q === selection.q) ?? null
      : null;
  const questionState = question?.state ?? "open";
  const isQuestionOpen = questionState === "open";

  const task =
    selection?.kind === "task" && view
      ? view.tasks.find((t) => t.id === selection.id) ?? null
      : null;
  const decision =
    selection?.kind === "decision" && view
      ? view.decisions.find((d) => d.d === selection.d) ?? null
      : null;

  const sendReply = async (
    qId: string,
    how: "ask" | "accept" | "reject" | "option",
    n?: number
  ) => {
    if (busyRef.current) return;
    busyRef.current = true;
    setBusy(true);
    try {
      await onReplyQuestion(qId, how, n, questionProjectId);
      setThreadScrollSignal((v) => v + 1);
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  };

  // Keyboard shortcuts while an OPEN Question Card is open (1-9, y, n, a)
  useEffect(() => {
    if (!question || !isQuestionOpen) return;
    const onKey = (e: KeyboardEvent) => {
      if (busyRef.current) return;
      if (isEditableTarget(e.target)) {
        return;
      }
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      if (e.key === "y" && question.pick) {
        e.preventDefault();
        void sendReply(question.q, "accept");
      } else if (e.key === "n" && question.pick) {
        e.preventDefault();
        void sendReply(question.q, "reject");
      } else if (e.key === "a") {
        e.preventDefault();
        void sendReply(question.q, "ask");
      } else if (e.key >= "1" && e.key <= "9") {
        const idx = Number(e.key);
        if (idx <= question.options.length) {
          e.preventDefault();
          void sendReply(question.q, "option", idx);
        }
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [question, isQuestionOpen, questionProjectId]);

  if (!selection) return null;

  const liveWork = task ? liveWorkingSecs(task, fetchedAtMs, nowMs) : 0;
  const waitSecs = task?.waiting_secs ?? 0;
  const totalTimeSecs = liveWork + waitSecs;
  const workShare =
    totalTimeSecs > 0 ? Math.round((liveWork / totalTimeSecs) * 100) : 0;
  const exp = task
    ? expectBadge(
        task,
        liveWork,
        settings.expectLongMult,
        settings.expectOverdueMult
      )
    : null;

  return (
    <div
      className="fixed inset-0 z-40 flex justify-end bg-black/50 backdrop-blur-[1px]"
      onClick={onClose}
    >
      <aside
        className={`flex h-full w-full flex-col border-l border-zinc-800 bg-zinc-900 shadow-2xl ${
          settings.drawerWidth === "wide" ? "max-w-2xl" : "max-w-lg"
        }`}
        onClick={(e) => e.stopPropagation()}
      >
        {/* Question Card (Project or Server Inbox) */}
        {(selection.kind === "question" ||
          selection.kind === "inbox_question") &&
          question && (
            <>
              <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-4">
                <div className="flex flex-wrap items-center gap-2">
                  {questionState === "answered" ? (
                    <CheckCircle2 className="h-4 w-4 text-emerald-400" />
                  ) : questionState === "retired" ? (
                    <XCircle className="h-4 w-4 text-zinc-400" />
                  ) : (
                    <HelpCircle className="h-4 w-4 text-amber-400" />
                  )}
                  <span className="font-mono text-sm font-semibold text-amber-200">
                    {question.q}
                  </span>
                  {isQuestionOpen ? (
                    <span
                      className={`rounded border px-1.5 py-0.5 font-mono text-[10px] font-semibold ${priorityStyle(question.priority).cls}`}
                    >
                      {priorityStyle(question.priority).label}
                    </span>
                  ) : (
                    <span
                      className={`rounded-full border px-2 py-0.5 font-mono text-[10px] font-semibold uppercase ${
                        questionState === "answered"
                          ? "border-emerald-500/35 bg-emerald-500/15 text-emerald-300"
                          : "border-zinc-700 bg-zinc-800 text-zinc-400"
                      }`}
                    >
                      {questionState}
                    </span>
                  )}
                  {questionProjectName && questionProjectId && onJumpToProject && (
                    <button
                      onClick={() => {
                        onJumpToProject(questionProjectId);
                        onClose();
                      }}
                      className="inline-flex items-center gap-1 rounded bg-zinc-800 px-1.5 py-0.5 text-[11px] font-medium text-zinc-200 hover:bg-zinc-700"
                    >
                      <span>{questionProjectName}</span>
                      <ArrowUpRight className="h-3 w-3 text-zinc-400" />
                    </button>
                  )}
                  {question.task && !isInboxQuestion && (
                    <button
                      onClick={() =>
                        onSelect({ kind: "task", id: question.task! })
                      }
                      className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[11px] text-zinc-300 hover:bg-zinc-700"
                    >
                      task {question.task}
                    </button>
                  )}
                  {question.task && isInboxQuestion && (
                    <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[11px] text-zinc-400">
                      task {question.task}
                    </span>
                  )}
                </div>
                <button
                  onClick={onClose}
                  className="rounded-md p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
                >
                  <X className="h-4 w-4" />
                </button>
              </div>

              <div
                ref={bodyScrollRef}
                className="flex-1 space-y-5 overflow-y-auto p-5"
              >
                <div>
                  <p className="text-base font-medium leading-snug text-zinc-100">
                    {question.text}
                  </p>
                  <p className="mt-1 text-xs text-zinc-500">
                    Asked {formatClock(question.asked)}
                  </p>
                </div>

                {question.why && (
                  <div className="rounded-xl border border-zinc-800 bg-zinc-950/70 p-3.5">
                    <div className="mb-1.5 flex items-center gap-1.5 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase">
                      <FileText className="h-3 w-3" />
                      <span>Context &amp; background</span>
                    </div>
                    <p className="whitespace-pre-wrap text-xs leading-relaxed text-zinc-200">
                      {question.why}
                    </p>
                  </div>
                )}

                {question.pick && (() => {
                  const hist = question.pick_history ?? [];
                  const prevPick = hist.length > 1 ? hist[hist.length - 2] : null;
                  const delta =
                    prevPick && question.sure !== null
                      ? question.sure - prevPick.sure
                      : 0;
                  const revisedText = prevPick && prevPick.text !== question.pick;
                  return (
                    <div className="rounded-xl border border-emerald-500/25 bg-emerald-500/[0.06] p-3.5">
                      <div className="flex items-center justify-between gap-2 text-xs">
                        <div className="flex items-center gap-1.5">
                          <span className="font-semibold text-emerald-300">
                            Agent recommendation
                          </span>
                          {revisedText && (
                            <span className="rounded bg-emerald-500/15 px-1.5 py-0.2 font-mono text-[10px] text-emerald-300">
                              revised
                            </span>
                          )}
                        </div>
                        {question.sure !== null && (
                          <div className="flex items-center gap-1.5 font-mono">
                            {prevPick && delta !== 0 && (
                              <span
                                title={`Previously ${prevPick.sure}%`}
                                className={`rounded px-1 py-0.2 text-[10px] font-semibold ${
                                  delta > 0
                                    ? "bg-emerald-500/15 text-emerald-300"
                                    : "bg-amber-500/15 text-amber-300"
                                }`}
                              >
                                {delta > 0 ? `+${delta}%` : `${delta}%`}
                              </span>
                            )}
                            <span
                              className={`font-semibold ${surenessStyle(question.sure)}`}
                            >
                              {question.sure}% sure
                            </span>
                          </div>
                        )}
                      </div>
                      <p className="mt-1.5 text-sm font-medium text-zinc-100">
                        {question.pick}
                      </p>
                    </div>
                  );
                })()}

                {!isQuestionOpen && question.resolution && (
                  <div
                    className={`rounded-xl border p-3.5 ${
                      questionState === "answered"
                        ? "border-emerald-500/30 bg-emerald-500/[0.07]"
                        : "border-zinc-700/80 bg-zinc-950/70"
                    }`}
                  >
                    <div className="flex items-center justify-between text-xs">
                      <span
                        className={`font-semibold ${
                          questionState === "answered"
                            ? "text-emerald-300"
                            : "text-zinc-300"
                        }`}
                      >
                        {questionState === "answered"
                          ? "Recorded answer"
                          : "Retired"}
                      </span>
                      {question.resolved_at && (
                        <span className="text-[10px] text-zinc-500">
                          {formatClock(question.resolved_at)}
                        </span>
                      )}
                    </div>
                    <p className="mt-1.5 whitespace-pre-wrap text-xs leading-relaxed text-zinc-100">
                      {question.resolution}
                    </p>
                  </div>
                )}

                {isQuestionOpen && question.recall_pending && (
                  <div className="rounded-xl border border-sky-500/30 bg-sky-500/10 px-3.5 py-2.5 text-xs text-sky-200">
                    {question.reply
                      ? `Reply queued (${question.reply.how}: ${question.reply.text}) — sent to the agent.`
                      : "Recall sent — the agent will ask this again in chat."}
                  </div>
                )}

                {isQuestionOpen && question.options.length > 0 && (
                  <div>
                    <div className="mb-2 text-[11px] font-semibold tracking-wider text-zinc-400 uppercase">
                      Choose an option (keys 1–{question.options.length})
                    </div>
                    <div className="space-y-2">
                      {question.options.map((opt, idx) => (
                        <button
                          key={idx}
                          disabled={busy}
                          onClick={() =>
                            void sendReply(question.q, "option", idx + 1)
                          }
                          className="flex w-full items-center gap-3 rounded-xl border border-zinc-800 bg-zinc-950/60 px-3.5 py-2.5 text-left text-xs text-zinc-200 transition hover:border-sky-500/50 hover:bg-sky-500/10 disabled:opacity-50"
                        >
                          <kbd className="flex h-5 w-5 shrink-0 items-center justify-center rounded bg-zinc-800 font-mono text-[11px] text-zinc-300">
                            {idx + 1}
                          </kbd>
                          <span className="leading-snug">{opt}</span>
                        </button>
                      ))}
                    </div>
                  </div>
                )}

                {/* Quick action buttons (open questions only) */}
                {isQuestionOpen && (
                  <div className="space-y-2 border-t border-zinc-800 pt-4">
                    {question.pick && (
                      <div className="grid grid-cols-2 gap-2">
                        <button
                          disabled={busy}
                          onClick={() => void sendReply(question.q, "accept")}
                          className="inline-flex items-center justify-center gap-1.5 rounded-xl bg-emerald-500 px-3 py-2 text-xs font-semibold text-zinc-950 transition hover:bg-emerald-400 disabled:opacity-50"
                        >
                          <Check className="h-3.5 w-3.5" />
                          <span>Accept pick (y)</span>
                        </button>
                        <button
                          disabled={busy}
                          onClick={() => void sendReply(question.q, "reject")}
                          className="inline-flex items-center justify-center gap-1.5 rounded-xl border border-rose-500/35 bg-rose-500/10 px-3 py-2 text-xs font-semibold text-rose-300 transition hover:bg-rose-500/20 disabled:opacity-50"
                        >
                          <XCircle className="h-3.5 w-3.5" />
                          <span>Reject pick (n)</span>
                        </button>
                      </div>
                    )}
                    <button
                      disabled={busy}
                      onClick={() => void sendReply(question.q, "ask")}
                      className="inline-flex w-full items-center justify-center gap-1.5 rounded-xl border border-zinc-700/80 bg-zinc-800/80 px-3 py-2 text-xs font-medium text-zinc-200 transition hover:bg-zinc-700 disabled:opacity-50"
                    >
                      <RotateCcw className="h-3.5 w-3.5" />
                      <span>Ask again in agent chat (a)</span>
                    </button>
                  </div>
                )}

                {/* Question conversation thread (messages + replies + history) */}
                {effectiveQuestionView ? (
                  <EntityThreadView
                    threadKey={`q:${questionProjectId ?? effectiveQuestionView.id}:${question.q}`}
                    scrollSignal={threadScrollSignal}
                    title="Conversation"
                    agents={effectiveQuestionView.agents}
                    master={effectiveQuestionView.master}
                    messages={effectiveQuestionView.messages.filter(
                      (m) => messageTarget(m) === question.q
                    )}
                    questionReplies={question.reply_history}
                    questionPickHistory={question.pick_history}
                    questionResolution={
                      !isQuestionOpen && question.resolution
                        ? {
                            state: questionState,
                            text: question.resolution,
                            at: question.resolved_at ?? null,
                          }
                        : null
                    }
                    emptyHint={
                      isQuestionOpen
                        ? "Discuss or answer in your own words below — the agent's replies stay in this thread."
                        : "No thread messages yet. Write below to reopen or continue this conversation."
                    }
                  />
                ) : isInboxQuestion ? (
                  <div className="rounded-xl border border-dashed border-zinc-800 px-3.5 py-3 text-xs text-zinc-500">
                    Loading conversation thread…
                  </div>
                ) : null}
              </div>

              {/* Pinned question thread composer (open AND resolved questions) */}
              {onSendMessage && (
                <EntityComposer
                  entityKey={`q:${questionProjectId ?? view?.id ?? ""}:${question.q}`}
                  label={
                    <>
                      {isQuestionOpen
                        ? "Discuss or answer in thread on "
                        : "Continue conversation on "}
                      <span className="font-mono text-zinc-200">
                        {question.q}
                      </span>
                    </>
                  }
                  placeholder={
                    isQuestionOpen
                      ? `Reply or ask about ${question.q}...`
                      : `Follow up on ${question.q}...`
                  }
                  voicePrompt={`${question.q}: ${question.text}`}
                  settings={settings}
                  agents={effectiveQuestionView?.agents}
                  master={effectiveQuestionView?.master}
                  disabled={busy}
                  onSend={async (text, to, idempotencyKey) => {
                    await onSendMessage(
                      text,
                      question.q,
                      questionProjectId,
                      to,
                      idempotencyKey
                    );
                    setThreadScrollSignal((v) => v + 1);
                  }}
                  onVoiceError={onVoiceError}
                />
              )}
            </>
          )}

        {/* Task Card */}
        {selection.kind === "task" && task && view && (
          <>
            <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-4">
              <div className="flex flex-wrap items-center gap-2">
                <span className="font-mono text-sm font-semibold text-zinc-300">
                  {task.id}
                </span>
                {task.priority !== null && task.priority !== undefined && (
                  <span
                    className={`rounded border px-1.5 py-0.5 font-mono text-[10px] font-semibold ${priorityStyle(task.priority).cls}`}
                  >
                    P{task.priority}
                  </span>
                )}
                <span
                  className={`rounded-full border px-2 py-0.5 font-mono text-[10px] font-semibold ${statusMeta(task.status).pill}`}
                >
                  {statusMeta(task.status).label}
                </span>
                {task.owner && (
                  <AgentBadge
                    handle={task.owner}
                    agents={view.agents}
                    master={view.master}
                  />
                )}
                {exp && (
                  <span
                    title={exp.title}
                    className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 font-mono text-[10px] font-medium ${exp.cls}`}
                  >
                    <Timer className="h-3 w-3" />
                    {exp.label}
                  </span>
                )}
              </div>
              <button
                onClick={onClose}
                className="rounded-md p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <div
              ref={bodyScrollRef}
              className="flex-1 space-y-5 overflow-y-auto p-5"
            >
              <div>
                <h3 className="text-base font-semibold leading-snug text-zinc-100">
                  {task.title}
                </h3>
                <div className="mt-1.5 flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap gap-3 text-[11px] text-zinc-500">
                    <span>Created {formatClock(task.created)}</span>
                    <span>Updated {formatClock(task.updated)}</span>
                  </div>
                  {onSetTaskPriority && (
                    <div className="flex items-center gap-1">
                      <span className="text-[10px] text-zinc-500">
                        Priority
                      </span>
                      {[0, 1, 2, 3].map((p) => {
                        const active = task.priority === p;
                        const style = priorityStyle(p);
                        return (
                          <button
                            key={p}
                            type="button"
                            disabled={busy}
                            onClick={async () => {
                              if (active || busyRef.current) return;
                              busyRef.current = true;
                              setBusy(true);
                              try {
                                await onSetTaskPriority(task.id, p);
                              } finally {
                                busyRef.current = false;
                                setBusy(false);
                              }
                            }}
                            className={`rounded border px-1.5 py-0.5 font-mono text-[10px] font-semibold transition disabled:opacity-50 ${
                              active
                                ? style.cls
                                : "border-zinc-800 bg-zinc-950 text-zinc-500 hover:border-zinc-700 hover:text-zinc-200"
                            }`}
                            title={`Set priority to P${p}`}
                          >
                            P{p}
                          </button>
                        );
                      })}
                    </div>
                  )}
                </div>
              </div>

              {(task.owner || task.offered_to) && (() => {
                const ownerAgent = findAgent(view.agents, task.owner);
                const ownerNorm = task.owner ? normalizeHandle(task.owner) : null;
                const ownerLocks = ownerNorm
                  ? (view.locks ?? []).filter(
                      (l) => normalizeHandle(l.owner) === ownerNorm
                    )
                  : [];
                return (
                  <div className="space-y-2">
                    {task.owner && (
                      <div className="flex flex-wrap items-center justify-between gap-2 rounded-xl border border-zinc-800 bg-zinc-950/70 px-3.5 py-2.5 text-xs">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="text-[11px] font-medium text-zinc-500">
                            Claimed by
                          </span>
                          <AgentBadge
                            handle={task.owner}
                            agents={view.agents}
                            master={view.master}
                          />
                          {ownerAgent && (
                            <span className="text-[10px] text-zinc-500">
                              {ownerAgent.tool} · {ownerAgent.mode}
                              {!ownerAgent.active ? " · offline" : ""}
                            </span>
                          )}
                        </div>
                        {ownerLocks.length > 0 && (
                          <div className="flex flex-wrap items-center gap-1">
                            {ownerLocks.map((l) => (
                              <span
                                key={l.resource}
                                title={l.reason ?? `Lock held by @${ownerNorm}`}
                                className="inline-flex items-center gap-1 rounded border border-amber-500/30 bg-amber-500/10 px-1.5 py-0.2 font-mono text-[10px] text-amber-300"
                              >
                                <Lock className="h-2.5 w-2.5" />
                                {l.resource}
                              </span>
                            ))}
                          </div>
                        )}
                      </div>
                    )}
                    {task.offered_to && (
                      <div className="rounded-xl border border-amber-500/30 bg-amber-500/[0.07] p-3 text-xs">
                        <div className="flex items-center justify-between gap-2 text-[10px]">
                          <div className="flex flex-wrap items-center gap-1.5">
                            <ArrowRightLeft className="h-3 w-3 text-amber-400" />
                            <span className="font-semibold text-amber-200">
                              Handoff offered
                            </span>
                            <AgentBadge
                              handle={task.offered_to.from}
                              agents={view.agents}
                              master={view.master}
                            />
                            <AgentBadge
                              handle={task.offered_to.to}
                              agents={view.agents}
                              master={view.master}
                              prefix="→"
                            />
                          </div>
                          <span className="text-zinc-500">
                            {formatClock(task.offered_to.at)}
                          </span>
                        </div>
                        {task.offered_to.note && (
                          <p className="mt-1.5 whitespace-pre-wrap text-xs leading-snug text-zinc-200">
                            {task.offered_to.note}
                          </p>
                        )}
                      </div>
                    )}
                  </div>
                );
              })()}

              {task.description && (
                <div className="rounded-xl border border-zinc-800 bg-zinc-950/70 p-3.5">
                  <div className="mb-1.5 flex items-center gap-1.5 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase">
                    <FileText className="h-3 w-3" />
                    <span>Details &amp; background</span>
                  </div>
                  <p className="whitespace-pre-wrap text-xs leading-relaxed text-zinc-200">
                    {task.description}
                  </p>
                </div>
              )}

              {task.pct !== null && (
                <div>
                  <div className="mb-1 flex items-center justify-between text-xs">
                    <span className="text-zinc-400">Progress</span>
                    <span className="font-mono font-semibold text-zinc-200">
                      {task.pct}%
                    </span>
                  </div>
                  <div className="h-2 overflow-hidden rounded-full bg-zinc-800">
                    <div
                      className="h-full rounded-full bg-sky-400"
                      style={{ width: `${task.pct}%` }}
                    />
                  </div>
                </div>
              )}

              {/* Working vs Waiting time bar */}
              {totalTimeSecs > 0 && (
                <div className="rounded-xl border border-zinc-800 bg-zinc-950/60 p-3">
                  <div className="mb-1.5 flex items-center justify-between text-[11px]">
                    <span className="inline-flex items-center gap-1 font-medium text-zinc-400">
                      <Clock className="h-3 w-3 text-zinc-500" />
                      Time spent
                    </span>
                    <span className="font-mono text-zinc-300">
                      {formatDurationSecs(totalTimeSecs)}
                    </span>
                  </div>
                  <div className="flex h-2 overflow-hidden rounded-full bg-zinc-800">
                    {liveWork > 0 && (
                      <div
                        className="h-full bg-sky-400"
                        style={{ width: `${workShare}%` }}
                        title={`Working: ${formatDurationSecs(liveWork)}`}
                      />
                    )}
                    {waitSecs > 0 && (
                      <div
                        className="h-full bg-amber-400"
                        style={{ width: `${100 - workShare}%` }}
                        title={`Waiting / Stalled: ${formatDurationSecs(waitSecs)}`}
                      />
                    )}
                  </div>
                  <div className="mt-1.5 flex items-center justify-between text-[10px] text-zinc-500">
                    <span className="flex items-center gap-1">
                      <span className="h-1.5 w-1.5 rounded-full bg-sky-400" />
                      working {formatDurationSecs(liveWork)}
                    </span>
                    <span className="flex items-center gap-1">
                      <span className="h-1.5 w-1.5 rounded-full bg-amber-400" />
                      waiting {formatDurationSecs(waitSecs)}
                    </span>
                  </div>
                </div>
              )}

              {task.msg && (
                <div className="rounded-xl border border-zinc-800 bg-zinc-950/70 p-3.5 text-xs text-zinc-200">
                  {task.msg}
                </div>
              )}

              {task.slow && (
                <div className="flex items-start gap-2 rounded-xl border border-amber-500/30 bg-amber-500/10 p-3 text-xs text-amber-200">
                  <Turtle className="mt-0.5 h-4 w-4 shrink-0 text-amber-400" />
                  <span>{task.slow}</span>
                </div>
              )}

              {task.stall && (
                <div className="rounded-xl border border-amber-500/30 bg-amber-500/10 p-3 text-xs text-amber-200">
                  {task.stall.question ? (
                    <button
                      onClick={() =>
                        onSelect({ kind: "question", q: task.stall!.question! })
                      }
                      className="font-medium underline underline-offset-2"
                    >
                      Waiting on {task.stall.question}
                    </button>
                  ) : (
                    <span>Stalled: {task.stall.reason}</span>
                  )}
                </div>
              )}

              {/* Context notes (newest first) */}
              {task.context && task.context.length > 0 && (
                <div>
                  <div className="mb-2 flex items-center gap-1.5 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase">
                    <FileText className="h-3 w-3" />
                    <span>Context ({task.context.length})</span>
                  </div>
                  <div className="space-y-2">
                    {task.context.map((note, idx) => (
                      <div
                        key={idx}
                        className="rounded-xl border border-zinc-800 bg-zinc-950/70 p-3"
                      >
                        <div className="mb-1 font-mono text-[10px] text-zinc-500">
                          {formatClock(note.at)}
                        </div>
                        <p className="whitespace-pre-wrap text-xs leading-relaxed text-zinc-300">
                          {note.text}
                        </p>
                      </div>
                    ))}
                  </div>
                </div>
              )}

              {/* Git delivery */}
              {(task.commits.length > 0 ||
                task.no_commit ||
                task.pushed ||
                task.pr) && (
                <div>
                  <div className="mb-2 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase">
                    Delivery
                  </div>
                  <div className="flex flex-wrap gap-2">
                    {task.commits.map((sha) => (
                      <span
                        key={sha}
                        className="inline-flex items-center gap-1 rounded-lg bg-zinc-800 px-2.5 py-1 font-mono text-xs text-zinc-200"
                      >
                        <GitCommitHorizontal className="h-3.5 w-3.5 text-emerald-400" />
                        {sha}
                      </span>
                    ))}
                    {task.no_commit && (
                      <span className="rounded-lg bg-zinc-800 px-2.5 py-1 text-xs text-zinc-400">
                        no commit needed
                      </span>
                    )}
                    {task.pushed && (
                      <span className="inline-flex items-center gap-1 rounded-lg bg-sky-500/15 px-2.5 py-1 font-mono text-xs text-sky-300">
                        <Globe className="h-3.5 w-3.5" />
                        {task.pushed}
                      </span>
                    )}
                    {task.pr && (
                      <span className="inline-flex items-center gap-1 rounded-lg bg-violet-500/15 px-2.5 py-1 font-mono text-xs text-violet-300">
                        <GitPullRequest className="h-3.5 w-3.5" />#
                        {task.pr.replace(/^#/, "")}
                      </span>
                    )}
                  </div>
                </div>
              )}

              {/* Linked questions (open + resolved) & decisions */}
              {allQuestions.filter((q) => q.task === task.id).length > 0 && (
                <div>
                  <div className="mb-2 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase">
                    Questions
                  </div>
                  <div className="space-y-1.5">
                    {allQuestions
                      .filter((q) => q.task === task.id)
                      .map((q) => {
                        const st = q.state ?? "open";
                        return (
                          <button
                            key={q.q}
                            onClick={() =>
                              onSelect({ kind: "question", q: q.q })
                            }
                            className={`flex w-full items-center gap-2 rounded-lg border px-3 py-2 text-left text-xs text-zinc-200 ${
                              st === "open"
                                ? "border-amber-500/25 bg-amber-500/5 hover:border-amber-400/50"
                                : "border-zinc-800 bg-zinc-950/60 hover:border-zinc-700"
                            }`}
                          >
                            <MessageCircleReply
                              className={`h-3.5 w-3.5 shrink-0 ${
                                st === "open"
                                  ? "text-amber-400"
                                  : st === "answered"
                                    ? "text-emerald-400"
                                    : "text-zinc-500"
                              }`}
                            />
                            <span className="font-mono font-semibold text-amber-200">
                              {q.q}
                            </span>
                            {st !== "open" && (
                              <span
                                className={`shrink-0 rounded px-1 py-0.2 font-mono text-[9px] uppercase ${
                                  st === "answered"
                                    ? "bg-emerald-500/15 text-emerald-300"
                                    : "bg-zinc-800 text-zinc-400"
                                }`}
                              >
                                {st}
                              </span>
                            )}
                            <span className="truncate">{q.text}</span>
                          </button>
                        );
                      })}
                  </div>
                </div>
              )}

              {view.decisions.filter((d) => d.task === task.id).length > 0 && (
                <div>
                  <div className="mb-2 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase">
                    Decisions
                  </div>
                  <div className="space-y-1.5">
                    {view.decisions
                      .filter((d) => d.task === task.id)
                      .map((d) => (
                        <button
                          key={d.d}
                          onClick={() =>
                            onSelect({ kind: "decision", d: d.d })
                          }
                          className="flex w-full items-center gap-2 rounded-lg border border-zinc-800 bg-zinc-950/60 px-3 py-2 text-left text-xs text-zinc-200 hover:border-zinc-700"
                        >
                          <span className="font-mono font-semibold text-violet-300">
                            {d.d}
                          </span>
                          <span className="truncate">{d.text}</span>
                        </button>
                      ))}
                  </div>
                </div>
              )}

              {/* Task-linked conversation thread */}
              <EntityThreadView
                threadKey={`t:${view.id}:${task.id}`}
                scrollSignal={threadScrollSignal}
                title="Task Thread"
                agents={view.agents}
                master={view.master}
                messages={view.messages.filter(
                  (m) => messageTarget(m) === task.id
                )}
              />

              {/* Task history timeline */}
              {task.history && task.history.length > 0 && (
                <div>
                  <div className="mb-2 flex items-center gap-1.5 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase">
                    <History className="h-3 w-3" />
                    <span>History ({task.history.length})</span>
                  </div>
                  <div className="divide-y divide-zinc-800/50 overflow-hidden rounded-xl border border-zinc-800 bg-zinc-950/60">
                    {task.history.map((h, idx) => (
                      <div key={idx} className="px-3 py-2 text-[11px]">
                        <div className="flex items-center justify-between gap-2 text-[10px] text-zinc-500">
                          <span className="font-mono">
                            {formatClock(h.at)}
                          </span>
                          {h.reconstructed && (
                            <span className="rounded bg-zinc-800 px-1 py-0.2 text-[9px] text-zinc-400">
                              backfilled
                            </span>
                          )}
                        </div>
                        <p className="mt-0.5 leading-snug text-zinc-300">
                          {h.text}
                        </p>
                      </div>
                    ))}
                  </div>
                </div>
              )}
            </div>

            {/* Pinned task thread composer */}
            {onSendMessage && (
              <EntityComposer
                entityKey={`t:${view.id}:${task.id}`}
                label={
                  <>
                    Reply or note in thread on task{" "}
                    <span className="font-mono text-zinc-200">{task.id}</span>
                  </>
                }
                placeholder={`Message about task ${task.id}...`}
                voicePrompt={`Task ${task.id}: ${task.title}`}
                settings={settings}
                agents={view.agents}
                master={view.master}
                defaultTo={
                  findAgent(view.agents, task.owner)?.active
                    ? findAgent(view.agents, task.owner)?.handle ?? null
                    : null
                }
                disabled={busy}
                onSend={async (text, to, idempotencyKey) => {
                  await onSendMessage(
                    text,
                    task.id,
                    undefined,
                    to,
                    idempotencyKey
                  );
                  setThreadScrollSignal((v) => v + 1);
                }}
                onVoiceError={onVoiceError}
              />
            )}
          </>
        )}

        {/* Decision Card */}
        {selection.kind === "decision" && decision && (
          <>
            <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-4">
              <div className="flex items-center gap-2">
                <Scale className="h-4 w-4 text-violet-400" />
                <span className="font-mono text-sm font-semibold text-violet-300">
                  {decision.d}
                </span>
                {decision.task && (
                  <button
                    onClick={() =>
                      onSelect({ kind: "task", id: decision.task! })
                    }
                    className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[11px] text-zinc-300 hover:bg-zinc-700"
                  >
                    task {decision.task}
                  </button>
                )}
                {decision.q &&
                  (allQuestions.some((q) => q.q === decision.q) ? (
                    <button
                      onClick={() =>
                        onSelect({ kind: "question", q: decision.q! })
                      }
                      className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[11px] text-amber-200 hover:bg-zinc-700"
                    >
                      {decision.q}
                    </button>
                  ) : (
                    <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[11px] text-zinc-400">
                      {decision.q}
                    </span>
                  ))}
              </div>
              <button
                onClick={onClose}
                className="rounded-md p-1 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <div
              ref={bodyScrollRef}
              className="flex-1 space-y-5 overflow-y-auto p-5"
            >
              <div>
                <div className="mb-1.5 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase">
                  Decision
                </div>
                <p className="text-base font-semibold leading-snug text-zinc-100">
                  {decision.text}
                </p>
                <p className="mt-1.5 text-xs text-zinc-500">
                  Recorded {formatClock(decision.at)}
                </p>
              </div>

              {decision.body && (
                <div className="rounded-xl border border-zinc-800 bg-zinc-950/70 p-3.5">
                  <div className="mb-1.5 flex items-center gap-1.5 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase">
                    <FileText className="h-3 w-3" />
                    <span>Context &amp; reasoning</span>
                  </div>
                  <p className="whitespace-pre-wrap text-xs leading-relaxed text-zinc-200">
                    {decision.body}
                  </p>
                </div>
              )}

              {decision.alts.length > 0 && (
                <div>
                  <div className="mb-2 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase">
                    Alternatives not taken
                  </div>
                  <div className="space-y-2">
                    {decision.alts.map((alt, i) => (
                      <div
                        key={i}
                        className="rounded-xl border border-zinc-800 bg-zinc-950/70 p-3 text-xs leading-relaxed text-zinc-300"
                      >
                        {alt}
                      </div>
                    ))}
                  </div>
                </div>
              )}

              {/* Decision-linked conversation thread */}
              {view && (
                <EntityThreadView
                  threadKey={`d:${view.id}:${decision.d}`}
                  scrollSignal={threadScrollSignal}
                  title="Decision Thread"
                  agents={view.agents}
                  master={view.master}
                  messages={view.messages.filter(
                    (m) => messageTarget(m) === decision.d
                  )}
                />
              )}
            </div>

            {/* Pinned decision thread composer */}
            {onSendMessage && view && (
              <EntityComposer
                entityKey={`d:${view.id}:${decision.d}`}
                label={
                  <>
                    Discuss or revisit decision{" "}
                    <span className="font-mono text-zinc-200">{decision.d}</span>
                  </>
                }
                placeholder={`Message about decision ${decision.d}...`}
                voicePrompt={`Decision ${decision.d}: ${decision.text}`}
                settings={settings}
                agents={view.agents}
                master={view.master}
                disabled={busy}
                onSend={async (text, to, idempotencyKey) => {
                  await onSendMessage(
                    text,
                    decision.d,
                    undefined,
                    to,
                    idempotencyKey
                  );
                  setThreadScrollSignal((v) => v + 1);
                }}
                onVoiceError={onVoiceError}
              />
            )}
          </>
        )}

        {/* Fallback when selected item vanished after a live update */}
        {(((selection.kind === "question" ||
          selection.kind === "inbox_question") &&
          !question) ||
          (selection.kind === "task" && !task) ||
          (selection.kind === "decision" && !decision)) && (
          <div className="flex flex-1 flex-col items-center justify-center p-6 text-center text-xs text-zinc-500">
            <p>This item is no longer active on the current board.</p>
            <button
              onClick={onClose}
              className="mt-3 rounded-lg bg-zinc-800 px-3 py-1.5 text-zinc-200 hover:bg-zinc-700"
            >
              Close
            </button>
          </div>
        )}
      </aside>
    </div>
  );
}
