import { useEffect, useRef, useState } from "react";
import {
  ArrowUpRight,
  Check,
  Clock,
  FileText,
  GitCommitHorizontal,
  GitPullRequest,
  Globe,
  HelpCircle,
  History,
  MessageCircleReply,
  MessageSquare,
  Mic,
  RotateCcw,
  Scale,
  Send,
  Timer,
  Turtle,
  X,
  XCircle,
} from "lucide-react";
import { startVoiceInput } from "../api";
import { isSendKey, type AppSettings } from "../settings";
import type {
  DrawerSelection,
  ProjectView,
  QuestionView,
} from "../types";
import {
  expectBadge,
  formatClock,
  formatDurationSecs,
  liveWorkingSecs,
  priorityStyle,
  statusMeta,
  surenessStyle,
} from "../utils";

interface DetailDrawerProps {
  view: ProjectView | null;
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
  onReplyQuestionText: (
    q: string,
    text: string,
    projectIdOverride?: string
  ) => Promise<void>;
  onSendMessage?: (text: string) => Promise<void>;
  onVoiceError?: (msg: string) => void;
}

export function DetailDrawer({
  view,
  inboxQuestion,
  fetchedAtMs,
  nowMs,
  settings,
  selection,
  onClose,
  onSelect,
  onJumpToProject,
  onReplyQuestion,
  onReplyQuestionText,
  onSendMessage,
  onVoiceError,
}: DetailDrawerProps) {
  const [busy, setBusy] = useState(false);
  const [customReply, setCustomReply] = useState("");
  const [taskNote, setTaskNote] = useState("");
  const [listening, setListening] = useState(false);
  const replyInputRef = useRef<HTMLTextAreaElement | null>(null);
  const taskNoteRef = useRef<HTMLTextAreaElement | null>(null);

  const isInboxQuestion = selection?.kind === "inbox_question";
  const question: QuestionView | null = isInboxQuestion
    ? inboxQuestion?.question ?? null
    : selection?.kind === "question" && view
      ? view.questions.find((q) => q.q === selection.q) ?? null
      : null;
  const questionProjectId = isInboxQuestion
    ? inboxQuestion?.projectId
    : undefined;
  const questionProjectName = isInboxQuestion
    ? inboxQuestion?.projectName
    : undefined;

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
    setBusy(true);
    try {
      await onReplyQuestion(qId, how, n, questionProjectId);
    } finally {
      setBusy(false);
    }
  };

  const sendCustomReply = async (qId: string) => {
    const trimmed = customReply.trim();
    if (!trimmed || busy) return;
    setBusy(true);
    try {
      await onReplyQuestionText(qId, trimmed, questionProjectId);
      setCustomReply("");
    } finally {
      setBusy(false);
    }
  };

  const handleVoiceReply = async (prompt: string) => {
    if (listening || busy) return;
    setListening(true);
    try {
      const res = await startVoiceInput(prompt, replyInputRef.current);
      if (res.kind === "text") {
        setCustomReply((prev) =>
          prev.trim() ? `${prev.trim()} ${res.text}` : res.text
        );
        replyInputRef.current?.focus();
      }
    } catch (err) {
      onVoiceError?.(String(err));
    } finally {
      setListening(false);
    }
  };

  const sendTaskNote = async (taskId: string) => {
    const trimmed = taskNote.trim();
    if (!trimmed || busy || !onSendMessage) return;
    setBusy(true);
    try {
      await onSendMessage(`[Task ${taskId}] ${trimmed}`);
      setTaskNote("");
    } finally {
      setBusy(false);
    }
  };

  const handleVoiceTaskNote = async (taskId: string, title: string) => {
    if (listening || busy) return;
    setListening(true);
    try {
      const res = await startVoiceInput(
        `Task ${taskId}: ${title}`,
        taskNoteRef.current
      );
      if (res.kind === "text") {
        setTaskNote((prev) =>
          prev.trim() ? `${prev.trim()} ${res.text}` : res.text
        );
        taskNoteRef.current?.focus();
      }
    } catch (err) {
      onVoiceError?.(String(err));
    } finally {
      setListening(false);
    }
  };

  // Clear drafts when switching items
  useEffect(() => {
    setCustomReply("");
  }, [question?.q]);

  useEffect(() => {
    setTaskNote("");
  }, [task?.id]);

  // Keyboard shortcuts while a Question Card is open (1-9, y, n, a)
  useEffect(() => {
    if (!question) return;
    const onKey = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      if (
        target &&
        (target.tagName === "INPUT" || target.tagName === "TEXTAREA")
      ) {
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
  }, [question, questionProjectId]);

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
                  <HelpCircle className="h-4 w-4 text-amber-400" />
                  <span className="font-mono text-sm font-semibold text-amber-200">
                    {question.q}
                  </span>
                  <span
                    className={`rounded border px-1.5 py-0.5 font-mono text-[10px] font-semibold ${priorityStyle(question.priority).cls}`}
                  >
                    {priorityStyle(question.priority).label}
                  </span>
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

              <div className="flex-1 space-y-5 overflow-y-auto p-5">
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

                {question.pick && (
                  <div className="rounded-xl border border-emerald-500/25 bg-emerald-500/[0.06] p-3.5">
                    <div className="flex items-center justify-between text-xs">
                      <span className="font-semibold text-emerald-300">
                        Agent recommendation
                      </span>
                      {question.sure !== null && (
                        <span
                          className={`font-mono font-semibold ${surenessStyle(question.sure)}`}
                        >
                          {question.sure}% sure
                        </span>
                      )}
                    </div>
                    <p className="mt-1.5 text-sm font-medium text-zinc-100">
                      {question.pick}
                    </p>
                  </div>
                )}

                {question.recall_pending && (
                  <div className="rounded-xl border border-sky-500/30 bg-sky-500/10 px-3.5 py-2.5 text-xs text-sky-200">
                    {question.reply
                      ? `Reply queued (${question.reply.how}: ${question.reply.text}) — sent to the agent.`
                      : "Recall sent — the agent will ask this again in chat."}
                  </div>
                )}

                {question.options.length > 0 && (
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

                {/* Custom voice or text answer */}
                <div className="space-y-2 border-t border-zinc-800 pt-4">
                  <div className="flex items-center justify-between text-[11px] font-semibold tracking-wider text-zinc-400 uppercase">
                    <span>Answer in your own words</span>
                    <span className="font-normal normal-case text-zinc-500">
                      Voice or text
                    </span>
                  </div>
                  <div className="flex items-end gap-1.5">
                    <textarea
                      ref={replyInputRef}
                      rows={2}
                      value={customReply}
                      onChange={(e) => setCustomReply(e.target.value)}
                      onKeyDown={(e) => {
                        if (isSendKey(e, settings.sendShortcut)) {
                          e.preventDefault();
                          void sendCustomReply(question.q);
                        }
                      }}
                      placeholder={
                        settings.sendShortcut === "mod_enter"
                          ? "Tap the mic or type (⌘/Ctrl+Enter to send)..."
                          : "Tap the mic to speak, or type your answer..."
                      }
                      className="min-h-[44px] max-h-32 flex-1 resize-none rounded-xl border border-zinc-800 bg-zinc-950 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-500 outline-none transition focus:border-sky-500/70"
                    />
                    <button
                      type="button"
                      disabled={busy || listening}
                      onClick={() => void handleVoiceReply(question.text)}
                      title="Dictate answer by voice"
                      className={`flex h-10 w-10 shrink-0 items-center justify-center rounded-xl border transition disabled:opacity-50 ${
                        listening
                          ? "animate-pulse border-rose-500/50 bg-rose-500/20 text-rose-300"
                          : "border-zinc-700/80 bg-zinc-800 text-zinc-200 hover:border-sky-500/50 hover:text-sky-300"
                      }`}
                    >
                      <Mic className="h-4 w-4" />
                    </button>
                    <button
                      type="button"
                      disabled={busy || !customReply.trim()}
                      onClick={() => void sendCustomReply(question.q)}
                      title="Send answer"
                      className="flex h-10 w-10 shrink-0 items-center justify-center rounded-xl bg-sky-500 text-zinc-950 transition hover:bg-sky-400 disabled:cursor-not-allowed disabled:opacity-40"
                    >
                      <Send className="h-4 w-4" />
                    </button>
                  </div>
                </div>

                {/* Action buttons */}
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
              </div>
            </>
          )}

        {/* Task Card */}
        {selection.kind === "task" && task && view && (
          <>
            <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-4">
              <div className="flex items-center gap-2">
                <span className="font-mono text-sm font-semibold text-zinc-300">
                  {task.id}
                </span>
                <span
                  className={`rounded-full border px-2 py-0.5 font-mono text-[10px] font-semibold ${statusMeta(task.status).pill}`}
                >
                  {statusMeta(task.status).label}
                </span>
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

            <div className="flex-1 space-y-5 overflow-y-auto p-5">
              <div>
                <h3 className="text-base font-semibold leading-snug text-zinc-100">
                  {task.title}
                </h3>
                <div className="mt-1.5 flex flex-wrap gap-3 text-[11px] text-zinc-500">
                  <span>Created {formatClock(task.created)}</span>
                  <span>Updated {formatClock(task.updated)}</span>
                </div>
              </div>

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

              {/* Linked open questions & decisions */}
              {view.questions.filter((q) => q.task === task.id).length > 0 && (
                <div>
                  <div className="mb-2 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase">
                    Open Questions
                  </div>
                  <div className="space-y-1.5">
                    {view.questions
                      .filter((q) => q.task === task.id)
                      .map((q) => (
                        <button
                          key={q.q}
                          onClick={() =>
                            onSelect({ kind: "question", q: q.q })
                          }
                          className="flex w-full items-center gap-2 rounded-lg border border-amber-500/25 bg-amber-500/5 px-3 py-2 text-left text-xs text-zinc-200 hover:border-amber-400/50"
                        >
                          <MessageCircleReply className="h-3.5 w-3.5 shrink-0 text-amber-400" />
                          <span className="font-mono font-semibold text-amber-200">
                            {q.q}
                          </span>
                          <span className="truncate">{q.text}</span>
                        </button>
                      ))}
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

              {/* Task-linked messages & replies */}
              {(() => {
                const prefix = `[Task ${task.id}]`;
                const linked = view.messages.filter((m) =>
                  m.text.startsWith(prefix)
                );
                if (linked.length === 0) return null;
                return (
                  <div>
                    <div className="mb-2 flex items-center gap-1.5 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase">
                      <MessageSquare className="h-3 w-3 text-sky-400" />
                      <span>Task Discussion ({linked.length})</span>
                    </div>
                    <div className="space-y-2">
                      {linked.map((m) => (
                        <div
                          key={m.m}
                          className="rounded-xl border border-zinc-800 bg-zinc-950/70 p-3 text-xs"
                        >
                          <div className="flex items-center justify-between gap-2 text-[10px]">
                            <div className="flex items-center gap-1.5">
                              <span className="font-mono font-semibold text-sky-300">
                                {m.m}
                              </span>
                              <span
                                className={`rounded px-1 py-0.2 ${
                                  m.delivered
                                    ? "bg-emerald-500/10 text-emerald-300"
                                    : "bg-amber-500/15 text-amber-300"
                                }`}
                              >
                                {m.delivered ? "delivered" : "waiting"}
                              </span>
                            </div>
                            <span className="text-zinc-500">
                              {formatClock(m.at)}
                            </span>
                          </div>
                          <p className="mt-1 whitespace-pre-wrap leading-snug text-zinc-100">
                            {m.text.slice(prefix.length).trim()}
                          </p>
                          {m.replies.length > 0 && (
                            <div className="mt-2 space-y-1.5 border-t border-zinc-800/80 pt-2">
                              {m.replies.map((r, i) => (
                                <div
                                  key={i}
                                  className="rounded-lg bg-zinc-900/90 px-2.5 py-1.5 text-[11px] text-zinc-300"
                                >
                                  <div className="mb-0.5 flex items-center justify-between text-[10px] text-zinc-500">
                                    <span className="font-medium text-emerald-300">
                                      Agent
                                    </span>
                                    <span>{formatClock(r.at)}</span>
                                  </div>
                                  <p className="whitespace-pre-wrap leading-snug">
                                    {r.text}
                                  </p>
                                </div>
                              ))}
                            </div>
                          )}
                        </div>
                      ))}
                    </div>
                  </div>
                );
              })()}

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

            {/* Pinned task-scoped question / correction composer */}
            {onSendMessage && (
              <div className="shrink-0 border-t border-zinc-800 bg-zinc-900/95 p-3">
                <div className="mb-1.5 flex items-center justify-between text-[10px] text-zinc-400">
                  <span className="font-medium">
                    Ask, clarify, or correct on task{" "}
                    <span className="font-mono text-zinc-200">{task.id}</span>
                  </span>
                  <span className="text-zinc-500">Voice or text</span>
                </div>
                <div className="flex items-end gap-1.5">
                  <textarea
                    ref={taskNoteRef}
                    rows={1}
                    value={taskNote}
                    onChange={(e) => setTaskNote(e.target.value)}
                    onKeyDown={(e) => {
                      if (isSendKey(e, settings.sendShortcut)) {
                        e.preventDefault();
                        void sendTaskNote(task.id);
                      }
                    }}
                    placeholder={
                      settings.sendShortcut === "mod_enter"
                        ? `Question or note about task ${task.id} (⌘/Ctrl+Enter to send)...`
                        : `Question or note about task ${task.id}...`
                    }
                    className="min-h-[36px] max-h-24 flex-1 resize-none rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-2 text-xs text-zinc-100 placeholder-zinc-500 outline-none transition focus:border-sky-500/70"
                  />
                  <button
                    type="button"
                    disabled={busy || listening}
                    onClick={() =>
                      void handleVoiceTaskNote(task.id, task.title)
                    }
                    title={`Dictate note about task ${task.id}`}
                    className={`flex h-9 w-9 shrink-0 items-center justify-center rounded-lg border transition disabled:opacity-50 ${
                      listening
                        ? "animate-pulse border-rose-500/50 bg-rose-500/20 text-rose-300"
                        : "border-zinc-700/80 bg-zinc-800 text-zinc-200 hover:border-sky-500/50 hover:text-sky-300"
                    }`}
                  >
                    <Mic className="h-3.5 w-3.5" />
                  </button>
                  <button
                    type="button"
                    disabled={busy || !taskNote.trim()}
                    onClick={() => void sendTaskNote(task.id)}
                    title={`Send about task ${task.id}`}
                    className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg bg-sky-500 text-zinc-950 transition hover:bg-sky-400 disabled:cursor-not-allowed disabled:opacity-40"
                  >
                    <Send className="h-3.5 w-3.5" />
                  </button>
                </div>
              </div>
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
                {decision.q && (
                  <span className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[11px] text-zinc-400">
                    {decision.q}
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

            <div className="flex-1 space-y-5 overflow-y-auto p-5">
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
            </div>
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
