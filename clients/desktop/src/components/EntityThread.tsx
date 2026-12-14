import { useEffect, useMemo, useRef, useState } from "react";
import { CheckCircle2, MessageSquare, Mic, Send, XCircle } from "lucide-react";
import { startVoiceInput } from "../api";
import { isSendKey, type AppSettings } from "../settings";
import type { MessageView, QuestionReplyHistoryItem, QuestionState } from "../types";
import { formatClock, messageBody } from "../utils";

export interface EntityThreadViewProps {
  messages: MessageView[];
  /** Optional question one-click reply history + resolution to interleave chronologically. */
  questionReplies?: QuestionReplyHistoryItem[];
  questionResolution?: {
    state: QuestionState;
    text: string;
    at: string | null;
  } | null;
  title?: string;
  emptyHint?: string;
}

type ThreadTurn =
  | {
      kind: "user_msg";
      key: string;
      at: string;
      m: string;
      from: string | null;
      delivered: boolean;
      text: string;
    }
  | {
      kind: "agent_reply";
      key: string;
      at: string;
      m: string;
      text: string;
    }
  | {
      kind: "q_reply";
      key: string;
      at: string;
      how: string;
      text: string;
    }
  | {
      kind: "q_resolution";
      key: string;
      at: string;
      state: QuestionState;
      text: string;
    };

function replyActionLabel(how: string): string {
  switch (how) {
    case "accept":
      return "Accepted pick";
    case "reject":
      return "Rejected pick";
    case "option":
      return "Chose option";
    case "text":
      return "Answered";
    default:
      return how;
  }
}

export function EntityThreadView({
  messages,
  questionReplies,
  questionResolution,
  title = "Thread",
  emptyHint,
}: EntityThreadViewProps) {
  const turns = useMemo<ThreadTurn[]>(() => {
    const items: ThreadTurn[] = [];
    for (const m of messages) {
      items.push({
        kind: "user_msg",
        key: `u:${m.m}`,
        at: m.at,
        m: m.m,
        from: m.from,
        delivered: m.delivered,
        text: messageBody(m),
      });
      m.replies.forEach((r, idx) => {
        items.push({
          kind: "agent_reply",
          key: `a:${m.m}:${idx}`,
          at: r.at,
          m: m.m,
          text: r.text,
        });
      });
    }
    if (questionReplies) {
      questionReplies.forEach((r, idx) => {
        items.push({
          kind: "q_reply",
          key: `qr:${idx}:${r.at}`,
          at: r.at,
          how: r.how,
          text: r.text,
        });
      });
    }
    if (
      questionResolution &&
      questionResolution.state !== "open" &&
      questionResolution.at
    ) {
      items.push({
        kind: "q_resolution",
        key: `qres:${questionResolution.at}`,
        at: questionResolution.at,
        state: questionResolution.state,
        text: questionResolution.text,
      });
    }
    items.sort((a, b) => a.at.localeCompare(b.at));
    return items;
  }, [messages, questionReplies, questionResolution]);

  if (turns.length === 0) {
    if (!emptyHint) return null;
    return (
      <div className="rounded-xl border border-dashed border-zinc-800 px-3.5 py-3 text-xs text-zinc-500">
        {emptyHint}
      </div>
    );
  }

  return (
    <div>
      <div className="mb-2 flex items-center gap-1.5 text-[11px] font-semibold tracking-wider text-zinc-500 uppercase">
        <MessageSquare className="h-3 w-3 text-sky-400" />
        <span>
          {title} ({turns.length})
        </span>
      </div>
      <div className="space-y-2">
        {turns.map((turn) => {
          if (turn.kind === "user_msg") {
            return (
              <div
                key={turn.key}
                className="rounded-xl border border-sky-500/20 bg-sky-500/[0.06] p-3 text-xs"
              >
                <div className="flex items-center justify-between gap-2 text-[10px]">
                  <div className="flex items-center gap-1.5">
                    <span className="font-semibold text-sky-300">You</span>
                    <span className="font-mono text-zinc-500">{turn.m}</span>
                    {turn.from && (
                      <span className="rounded bg-zinc-800/80 px-1 py-0.2 text-zinc-400">
                        {turn.from}
                      </span>
                    )}
                    <span
                      className={`rounded px-1 py-0.2 ${
                        turn.delivered
                          ? "bg-emerald-500/10 text-emerald-300"
                          : "bg-amber-500/15 text-amber-300"
                      }`}
                    >
                      {turn.delivered ? "delivered" : "waiting"}
                    </span>
                  </div>
                  <span className="text-zinc-500">{formatClock(turn.at)}</span>
                </div>
                <p className="mt-1.5 whitespace-pre-wrap leading-snug text-zinc-100">
                  {turn.text}
                </p>
              </div>
            );
          }
          if (turn.kind === "agent_reply") {
            return (
              <div
                key={turn.key}
                className="ml-3 rounded-xl border border-emerald-500/20 bg-zinc-950/90 p-3 text-xs"
              >
                <div className="flex items-center justify-between gap-2 text-[10px]">
                  <div className="flex items-center gap-1.5">
                    <span className="font-semibold text-emerald-300">Agent</span>
                    <span className="font-mono text-zinc-500">re: {turn.m}</span>
                  </div>
                  <span className="text-zinc-500">{formatClock(turn.at)}</span>
                </div>
                <p className="mt-1.5 whitespace-pre-wrap leading-snug text-zinc-200">
                  {turn.text}
                </p>
              </div>
            );
          }
          if (turn.kind === "q_reply") {
            return (
              <div
                key={turn.key}
                className="rounded-xl border border-sky-500/20 bg-sky-500/[0.06] p-3 text-xs"
              >
                <div className="flex items-center justify-between gap-2 text-[10px]">
                  <span className="font-semibold text-sky-300">
                    You · {replyActionLabel(turn.how)}
                  </span>
                  <span className="text-zinc-500">{formatClock(turn.at)}</span>
                </div>
                <p className="mt-1.5 whitespace-pre-wrap leading-snug text-zinc-100">
                  {turn.text}
                </p>
              </div>
            );
          }
          const answered = turn.state === "answered";
          return (
            <div
              key={turn.key}
              className={`ml-3 rounded-xl border p-3 text-xs ${
                answered
                  ? "border-emerald-500/25 bg-emerald-500/[0.07]"
                  : "border-zinc-700/80 bg-zinc-950/70"
              }`}
            >
              <div className="flex items-center justify-between gap-2 text-[10px]">
                <span
                  className={`inline-flex items-center gap-1 font-semibold ${
                    answered ? "text-emerald-300" : "text-zinc-400"
                  }`}
                >
                  {answered ? (
                    <CheckCircle2 className="h-3 w-3" />
                  ) : (
                    <XCircle className="h-3 w-3" />
                  )}
                  <span>{answered ? "Marked answered" : "Marked retired"}</span>
                </span>
                <span className="text-zinc-500">{formatClock(turn.at)}</span>
              </div>
              <p className="mt-1.5 whitespace-pre-wrap leading-snug text-zinc-200">
                {turn.text}
              </p>
            </div>
          );
        })}
      </div>
    </div>
  );
}

interface EntityComposerProps {
  /** Changes when the user switches to a different entity, resetting the draft. */
  entityKey: string;
  label: React.ReactNode;
  placeholder: string;
  voicePrompt: string;
  settings: AppSettings;
  disabled?: boolean;
  onSend: (text: string) => Promise<void>;
  onVoiceError?: (msg: string) => void;
}

export function EntityComposer({
  entityKey,
  label,
  placeholder,
  voicePrompt,
  settings,
  disabled = false,
  onSend,
  onVoiceError,
}: EntityComposerProps) {
  const [draft, setDraft] = useState("");
  const [busy, setBusy] = useState(false);
  const [listening, setListening] = useState(false);
  const inputRef = useRef<HTMLTextAreaElement | null>(null);

  useEffect(() => {
    setDraft("");
  }, [entityKey]);

  const submit = async () => {
    const trimmed = draft.trim();
    if (!trimmed || busy || disabled) return;
    setBusy(true);
    try {
      await onSend(trimmed);
      setDraft("");
    } finally {
      setBusy(false);
    }
  };

  const handleVoice = async () => {
    if (listening || busy || disabled) return;
    setListening(true);
    try {
      const res = await startVoiceInput(voicePrompt, inputRef.current);
      if (res.kind === "text") {
        setDraft((prev) => (prev.trim() ? `${prev.trim()} ${res.text}` : res.text));
        inputRef.current?.focus();
      }
    } catch (err) {
      onVoiceError?.(String(err));
    } finally {
      setListening(false);
    }
  };

  return (
    <div className="shrink-0 border-t border-zinc-800 bg-zinc-900/95 p-3">
      <div className="mb-1.5 flex items-center justify-between text-[10px] text-zinc-400">
        <span className="font-medium">{label}</span>
        <span className="text-zinc-500">Voice or text</span>
      </div>
      <div className="flex items-end gap-1.5">
        <textarea
          ref={inputRef}
          rows={1}
          value={draft}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (isSendKey(e, settings.sendShortcut)) {
              e.preventDefault();
              void submit();
            }
          }}
          placeholder={
            settings.sendShortcut === "mod_enter"
              ? `${placeholder} (⌘/Ctrl+Enter to send)`
              : placeholder
          }
          className="min-h-[36px] max-h-28 flex-1 resize-none rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-2 text-xs text-zinc-100 placeholder-zinc-500 outline-none transition focus:border-sky-500/70"
        />
        <button
          type="button"
          disabled={busy || listening || disabled}
          onClick={() => void handleVoice()}
          title="Dictate reply by voice"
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
          disabled={busy || disabled || !draft.trim()}
          onClick={() => void submit()}
          title="Send in thread"
          className="flex h-9 w-9 shrink-0 items-center justify-center rounded-lg bg-sky-500 text-zinc-950 transition hover:bg-sky-400 disabled:cursor-not-allowed disabled:opacity-40"
        >
          <Send className="h-3.5 w-3.5" />
        </button>
      </div>
    </div>
  );
}
