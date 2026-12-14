import { useEffect, useMemo, useRef, useState } from "react";
import {
  CheckCircle2,
  ChevronDown,
  MessageSquare,
  Mic,
  Send,
  Sparkles,
  XCircle,
} from "lucide-react";
import { newIdempotencyKey, startVoiceInput } from "../api";
import { isSendKey, type AppSettings } from "../settings";
import type {
  AgentView,
  MessageView,
  QuestionPickHistoryItem,
  QuestionReplyHistoryItem,
  QuestionState,
} from "../types";
import {
  agentColorStyle,
  findAgent,
  formatClock,
  messageBody,
  normalizeHandle,
  resolveRecipientAgent,
  surenessStyle,
  syncTextareaHeight,
  undeliveredStatusLabel,
} from "../utils";

export interface AgentBadgeProps {
  handle: string | null | undefined;
  agents?: AgentView[];
  master?: string | null;
  prefix?: string;
  fallback?: string;
  showStar?: boolean;
  className?: string;
}

export function AgentBadge({
  handle,
  agents,
  master,
  prefix,
  fallback = "Agent",
  showStar = true,
  className = "",
}: AgentBadgeProps) {
  if (!handle) {
    if (!fallback) return null;
    return (
      <span className={`font-semibold text-emerald-300 ${className}`}>
        {fallback}
      </span>
    );
  }
  const norm = normalizeHandle(handle);
  const agent = findAgent(agents, norm);
  const isMaster =
    showStar &&
    Boolean(
      agent?.is_master || (master && normalizeHandle(master) === norm)
    );
  const style = agentColorStyle(agent?.color);
  const tooltip = agent
    ? `@${norm} (${agent.tool} · ${agent.mode}${isMaster ? " · master" : ""}${agent.active ? "" : " · offline"})`
    : `@${norm}${isMaster ? " (master)" : ""}`;

  return (
    <span
      title={tooltip}
      className={`inline-flex shrink-0 items-center gap-0.5 rounded border px-1.5 py-0.2 font-mono text-[10px] font-medium ${style.badge} ${className}`}
    >
      {prefix && <span className="opacity-75">{prefix}</span>}
      <span>@{norm}</span>
      {isMaster && (
        <span className="text-amber-300" aria-label="master">
          ★
        </span>
      )}
    </span>
  );
}

export interface RecipientSelectorProps {
  agents?: AgentView[];
  master?: string | null;
  value: string | null;
  isExplicit?: boolean;
  onChange: (handle: string | null) => void;
  disabled?: boolean;
}

export function RecipientSelector({
  agents,
  master,
  value,
  isExplicit = true,
  onChange,
  disabled = false,
}: RecipientSelectorProps) {
  const activeAgents = useMemo(
    () =>
      (agents ?? [])
        .filter((a) => a.active)
        .sort((a, b) => {
          const am = a.is_master || (master && a.handle === normalizeHandle(master)) ? 0 : 1;
          const bm = b.is_master || (master && b.handle === normalizeHandle(master)) ? 0 : 1;
          if (am !== bm) return am - bm;
          return a.handle.localeCompare(b.handle);
        }),
    [agents, master]
  );

  // Auto-clear stale selections that no longer exist in the roster, or implicit offline selections.
  useEffect(() => {
    if (!value || !agents) return;
    const found = findAgent(agents, value);
    if (!found || (!isExplicit && !found.active)) {
      onChange(null);
    }
  }, [value, agents, isExplicit, onChange]);

  const autoAgent = resolveRecipientAgent(agents, master, null);
  const selectedAgent = resolveRecipientAgent(agents, master, value, isExplicit);
  if (!selectedAgent) return null;

  const options: AgentView[] = [...activeAgents];
  if (!options.some((a) => a.handle === selectedAgent.handle)) {
    options.push(selectedAgent);
  }

  const color = agentColorStyle(selectedAgent.color);
  const selectedIsMaster = Boolean(
    selectedAgent.is_master ||
      (master && selectedAgent.handle === normalizeHandle(master))
  );
  const autoIsMaster = Boolean(
    autoAgent &&
      (autoAgent.is_master ||
        (master && autoAgent.handle === normalizeHandle(master)))
  );
  const showSelect =
    options.length > 1 ||
    (value !== null &&
      (!selectedAgent.active ||
        !autoAgent ||
        selectedAgent.handle !== autoAgent.handle));

  // Solo push mode: collapse redundant `To: @handle ★` chrome when there's a single active push agent.
  if (!showSelect && selectedAgent.active && selectedAgent.mode === "push") {
    return null;
  }

  return (
    <div className="mb-1.5 flex flex-wrap items-center gap-x-2 gap-y-1 text-[10px]">
      <div className="flex items-center gap-1">
        <span className="text-zinc-500">To:</span>
        {!showSelect ? (
          <span
            className={`inline-flex items-center gap-1 rounded-full border px-2 py-0.5 font-mono font-medium ${color.badge}`}
          >
            <span>@{selectedAgent.handle}</span>
            {selectedIsMaster && <span className="text-amber-300">★</span>}
            {selectedAgent.mode === "pull" && (
              <span className="opacity-80">(pull)</span>
            )}
            {!selectedAgent.active && (
              <span className="opacity-70">(offline)</span>
            )}
          </span>
        ) : (
          <div className="relative inline-flex items-center">
            <select
              aria-label="Message recipient"
              disabled={disabled}
              value={value !== null ? selectedAgent.handle : ""}
              onChange={(e) => onChange(e.target.value || null)}
              className={`cursor-pointer appearance-none rounded-full border py-0.5 pr-5 pl-2 font-mono text-[10px] font-medium outline-none transition disabled:cursor-not-allowed disabled:opacity-50 ${color.badge}`}
            >
              <option value="" className="bg-zinc-900 text-zinc-100">
                {autoAgent
                  ? `Auto (@${autoAgent.handle}${autoIsMaster ? " ★" : ""})`
                  : "Auto (master)"}
              </option>
              {options.map((a) => {
                const isM = Boolean(
                  a.is_master || (master && a.handle === normalizeHandle(master))
                );
                const suffix = `${isM ? " ★" : ""}${a.mode === "pull" ? " (pull)" : ""}${!a.active ? " (offline)" : ""}`;
                return (
                  <option
                    key={a.handle}
                    value={a.handle}
                    className="bg-zinc-900 text-zinc-100"
                  >
                    @{a.handle}
                    {suffix}
                  </option>
                );
              })}
            </select>
            <ChevronDown className="pointer-events-none absolute right-1.5 h-2.5 w-2.5 opacity-80" />
          </div>
        )}
      </div>

      {selectedAgent.mode === "pull" && selectedAgent.active && (
        <span className="inline-flex items-center gap-1 text-[10px] text-amber-300/85">
          <span className="h-1.5 w-1.5 shrink-0 rounded-full bg-amber-400" />
          pull agent — delivers on next tool/stop/prompt
        </span>
      )}
      {!selectedAgent.active && (
        <span className="inline-flex items-center gap-1.5 text-[10px] text-zinc-500">
          <span>offline — queues until next session</span>
          {value !== null && (
            <button
              type="button"
              disabled={disabled}
              onClick={() => onChange(null)}
              className="rounded border border-zinc-700 bg-zinc-800 px-1.5 py-0.2 font-medium text-zinc-300 transition hover:border-zinc-600 hover:text-zinc-100 disabled:opacity-50"
            >
              Use auto
            </button>
          )}
        </span>
      )}
    </div>
  );
}

export interface EntityThreadViewProps {
  messages: MessageView[];
  agents?: AgentView[];
  master?: string | null;
  /** Optional question one-click reply history + resolution to interleave chronologically. */
  questionReplies?: QuestionReplyHistoryItem[];
  /** Optional pick/confidence history (revisions after the initial pick interleave in the thread). */
  questionPickHistory?: QuestionPickHistoryItem[];
  questionResolution?: {
    state: QuestionState;
    text: string;
    at: string | null;
  } | null;
  /** Unique identifier for the current entity's thread (resets scroll tracking on switch). */
  threadKey?: string;
  /** Increment when the user sends a message/reply to force-scroll to the latest turn. */
  scrollSignal?: number;
  title?: string;
  emptyHint?: string;
}

function findScrollParent(el: HTMLElement | null): HTMLElement | null {
  let cur = el?.parentElement ?? null;
  while (cur) {
    const oy = getComputedStyle(cur).overflowY;
    if (oy === "auto" || oy === "scroll") return cur;
    cur = cur.parentElement;
  }
  return null;
}

type ThreadTurn =
  | {
      kind: "user_msg";
      key: string;
      at: string;
      m: string;
      from: string | null;
      by?: string | null;
      to?: string | null;
      delivered_by?: string | null;
      delivered: boolean;
      text: string;
    }
  | {
      kind: "agent_reply";
      key: string;
      at: string;
      m: string;
      by?: string | null;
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
      kind: "q_pick_update";
      key: string;
      at: string;
      prevSure: number;
      sure: number;
      pickChanged: boolean;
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
  agents,
  master,
  questionReplies,
  questionPickHistory,
  questionResolution,
  threadKey,
  scrollSignal = 0,
  title = "Thread",
  emptyHint,
}: EntityThreadViewProps) {
  const endRef = useRef<HTMLDivElement | null>(null);
  const stickToBottomRef = useRef(true);
  const programmaticUntilRef = useRef(0);
  const prevThreadKeyRef = useRef<string | undefined>(threadKey);
  const prevTurnCountRef = useRef<number | null>(null);
  const prevLastKeyRef = useRef<string | null>(null);
  const prevSignalRef = useRef(scrollSignal);

  const turns = useMemo<ThreadTurn[]>(() => {
    const items: ThreadTurn[] = [];
    for (const m of messages) {
      items.push({
        kind: "user_msg",
        key: `u:${m.m}`,
        at: m.at,
        m: m.m,
        from: m.from,
        by: m.by,
        to: m.to,
        delivered_by: m.delivered_by,
        delivered: m.delivered,
        text: messageBody(m),
      });
      m.replies.forEach((r, idx) => {
        items.push({
          kind: "agent_reply",
          key: `a:${m.m}:${idx}`,
          at: r.at,
          m: m.m,
          by: r.by,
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
    if (questionPickHistory && questionPickHistory.length > 1) {
      for (let i = 1; i < questionPickHistory.length; i++) {
        const prev = questionPickHistory[i - 1];
        const cur = questionPickHistory[i];
        items.push({
          kind: "q_pick_update",
          key: `qp:${i}:${cur.at}:${cur.sure}`,
          at: cur.at,
          prevSure: prev.sure,
          sure: cur.sure,
          pickChanged: prev.text !== cur.text,
          text: cur.text,
        });
      }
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
  }, [messages, questionReplies, questionPickHistory, questionResolution]);

  const lastTurnKey = turns.length > 0 ? turns[turns.length - 1].key : null;
  const hasTurns = turns.length > 0;

  // Track whether the user has manually scrolled away from the bottom of the thread,
  // interrupt programmatic scroll immediately on user gesture, and keep bottom pinned
  // when container height shrinks (e.g. mobile soft keyboard opening).
  useEffect(() => {
    const endEl = endRef.current;
    const container = findScrollParent(endEl);
    if (!endEl || !container) return;

    const onScroll = () => {
      if (Date.now() < programmaticUntilRef.current) return;
      const containerRect = container.getBoundingClientRect();
      const endRect = endEl.getBoundingClientRect();
      const belowFold = endRect.bottom - containerRect.bottom;
      const aboveFold = containerRect.top - endRect.bottom;
      stickToBottomRef.current = belowFold <= 140 && aboveFold <= 40;
    };

    const onUserGesture = () => {
      programmaticUntilRef.current = 0;
    };

    container.addEventListener("scroll", onScroll, { passive: true });
    container.addEventListener("wheel", onUserGesture, { passive: true });
    container.addEventListener("touchstart", onUserGesture, { passive: true });
    container.addEventListener("pointerdown", onUserGesture, { passive: true });

    let ro: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined") {
      let prevHeight = container.clientHeight;
      ro = new ResizeObserver(() => {
        const nextHeight = container.clientHeight;
        if (nextHeight === prevHeight) return;
        prevHeight = nextHeight;
        if (!stickToBottomRef.current) return;
        const containerRect = container.getBoundingClientRect();
        const endRect = endEl.getBoundingClientRect();
        const delta = endRect.bottom - containerRect.bottom + 16;
        if (delta > 0) {
          programmaticUntilRef.current = Date.now() + 200;
          container.scrollTo({
            top: container.scrollTop + delta,
            behavior: "auto",
          });
        }
      });
      ro.observe(container);
    }

    return () => {
      container.removeEventListener("scroll", onScroll);
      container.removeEventListener("wheel", onUserGesture);
      container.removeEventListener("touchstart", onUserGesture);
      container.removeEventListener("pointerdown", onUserGesture);
      ro?.disconnect();
    };
  }, [threadKey, hasTurns]);

  // Auto-scroll to the latest turn when sending or when new messages/replies arrive.
  useEffect(() => {
    const keyChanged = prevThreadKeyRef.current !== threadKey;
    if (keyChanged) {
      prevThreadKeyRef.current = threadKey;
      prevTurnCountRef.current = turns.length;
      prevLastKeyRef.current = lastTurnKey;
      prevSignalRef.current = scrollSignal;
      stickToBottomRef.current = true;
      return;
    }

    const signalChanged = prevSignalRef.current !== scrollSignal;
    const grew =
      prevTurnCountRef.current !== null &&
      (turns.length > prevTurnCountRef.current ||
        (lastTurnKey !== null && lastTurnKey !== prevLastKeyRef.current));

    prevTurnCountRef.current = turns.length;
    prevLastKeyRef.current = lastTurnKey;
    prevSignalRef.current = scrollSignal;

    if (!signalChanged && !grew) return;
    if (!signalChanged && !stickToBottomRef.current) return;
    if (turns.length === 0) return;

    stickToBottomRef.current = true;
    programmaticUntilRef.current = Date.now() + 700;

    const raf = requestAnimationFrame(() => {
      const endEl = endRef.current;
      if (!endEl) return;
      const container = findScrollParent(endEl);
      if (container) {
        const containerRect = container.getBoundingClientRect();
        const endRect = endEl.getBoundingClientRect();
        const delta = endRect.bottom - containerRect.bottom + 16;
        const aboveTop = endRect.top < containerRect.top;
        if (delta > 0 || (signalChanged && aboveTop)) {
          container.scrollTo({
            top: Math.max(0, container.scrollTop + delta),
            behavior: "smooth",
          });
        }
      } else {
        endEl.scrollIntoView({ behavior: "smooth", block: "end" });
      }
    });
    return () => cancelAnimationFrame(raf);
  }, [threadKey, turns.length, lastTurnKey, scrollSignal]);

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
            const isAgentSent = Boolean(turn.by);
            return (
              <div
                key={turn.key}
                className={`rounded-xl border p-3 text-xs ${
                  isAgentSent
                    ? "border-zinc-700/80 bg-zinc-950/90"
                    : "border-sky-500/20 bg-sky-500/[0.06]"
                }`}
              >
                <div className="flex items-center justify-between gap-2 text-[10px]">
                  <div className="flex flex-wrap items-center gap-1.5">
                    {isAgentSent ? (
                      <AgentBadge
                        handle={turn.by}
                        agents={agents}
                        master={master}
                      />
                    ) : (
                      <span className="font-semibold text-sky-300">You</span>
                    )}
                    {turn.to && (
                      <AgentBadge
                        handle={turn.to}
                        agents={agents}
                        master={master}
                        prefix="→"
                      />
                    )}
                    <span className="font-mono text-zinc-500">{turn.m}</span>
                    {!isAgentSent && turn.from && (
                      <span className="rounded bg-zinc-800/80 px-1 py-0.2 text-zinc-400">
                        {turn.from}
                      </span>
                    )}
                    <span
                      title={
                        turn.delivered_by
                          ? `Delivered by @${normalizeHandle(turn.delivered_by)}`
                          : undefined
                      }
                      className={`rounded px-1 py-0.2 ${
                        turn.delivered
                          ? "bg-emerald-500/10 text-emerald-300"
                          : "bg-amber-500/15 text-amber-300"
                      }`}
                    >
                      {turn.delivered
                        ? "delivered"
                        : undeliveredStatusLabel(turn.to, agents, master)}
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
            const replyAgent = findAgent(agents, turn.by);
            const borderCls = turn.by
              ? agentColorStyle(replyAgent?.color).border
              : "border-emerald-500/20";
            return (
              <div
                key={turn.key}
                className={`ml-3 rounded-xl border bg-zinc-950/90 p-3 text-xs ${borderCls}`}
              >
                <div className="flex items-center justify-between gap-2 text-[10px]">
                  <div className="flex flex-wrap items-center gap-1.5">
                    <AgentBadge
                      handle={turn.by}
                      agents={agents}
                      master={master}
                      fallback="Agent"
                    />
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
          if (turn.kind === "q_pick_update") {
            const delta = turn.sure - turn.prevSure;
            const deltaLabel =
              delta > 0 ? `+${delta}%` : delta < 0 ? `${delta}%` : null;
            return (
              <div
                key={turn.key}
                className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-emerald-500/20 bg-emerald-500/[0.04] px-2.5 py-1.5 text-[11px]"
              >
                <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                  <Sparkles className="h-3 w-3 shrink-0 text-emerald-400" />
                  <span className="font-medium text-emerald-300">
                    {turn.pickChanged
                      ? "Pick revised"
                      : "Confidence updated"}
                  </span>
                  <span className="font-mono text-[10px] text-zinc-400">
                    {turn.prevSure}% →{" "}
                    <span
                      className={`font-semibold ${surenessStyle(turn.sure)}`}
                    >
                      {turn.sure}%
                    </span>
                  </span>
                  {deltaLabel && (
                    <span
                      className={`rounded px-1 py-0.2 font-mono text-[9px] font-semibold ${
                        delta > 0
                          ? "bg-emerald-500/15 text-emerald-300"
                          : "bg-amber-500/15 text-amber-300"
                      }`}
                    >
                      {deltaLabel}
                    </span>
                  )}
                  {turn.pickChanged && (
                    <span className="truncate text-zinc-300">
                      · {turn.text}
                    </span>
                  )}
                </div>
                <span className="shrink-0 text-[10px] text-zinc-500">
                  {formatClock(turn.at)}
                </span>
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
        <div ref={endRef} className="h-px" />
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
  agents?: AgentView[];
  master?: string | null;
  /** Default recipient handle when the user has not explicitly chosen one (used only while active). */
  defaultTo?: string | null;
  disabled?: boolean;
  onSend: (
    text: string,
    to?: string | null,
    idempotencyKey?: string
  ) => Promise<void>;
  onVoiceError?: (msg: string) => void;
}

export function EntityComposer({
  entityKey,
  label,
  placeholder,
  voicePrompt,
  settings,
  agents,
  master,
  defaultTo = null,
  disabled = false,
  onSend,
  onVoiceError,
}: EntityComposerProps) {
  const [draft, setDraft] = useState("");
  const [userTo, setUserTo] = useState<string | null | undefined>(undefined);
  const [busy, setBusy] = useState(false);
  const [listening, setListening] = useState(false);
  const inputRef = useRef<HTMLTextAreaElement | null>(null);
  const entityKeyRef = useRef(entityKey);
  entityKeyRef.current = entityKey;
  const pendingKeyRef = useRef<{ sig: string; key: string } | null>(null);

  useEffect(() => {
    setDraft("");
    setUserTo(undefined);
    pendingKeyRef.current = null;
  }, [entityKey]);

  useEffect(() => {
    syncTextareaHeight(inputRef.current);
  }, [draft, entityKey, settings.fontScale]);

  const implicitTo = useMemo(() => {
    if (!defaultTo) return null;
    const a = findAgent(agents, defaultTo);
    return a?.active ? a.handle : null;
  }, [agents, defaultTo]);

  const selectedTo = userTo !== undefined ? userTo : implicitTo;
  const isExplicit = userTo !== undefined && userTo !== null;
  const effectiveRecipient = resolveRecipientAgent(
    agents,
    master,
    selectedTo,
    isExplicit
  );

  const submit = async () => {
    const trimmed = draft.trim();
    if (!trimmed || busy || disabled) return;
    const sentEntityKey = entityKey;
    const toHandle =
      selectedTo !== null ? (effectiveRecipient?.handle ?? selectedTo) : null;
    const sig = `${sentEntityKey}\0${toHandle ?? ""}\0${trimmed}`;
    if (!pendingKeyRef.current || pendingKeyRef.current.sig !== sig) {
      pendingKeyRef.current = { sig, key: newIdempotencyKey() };
    }
    const idempotencyKey = pendingKeyRef.current.key;
    setBusy(true);
    try {
      await onSend(trimmed, toHandle, idempotencyKey);
      pendingKeyRef.current = null;
      if (entityKeyRef.current === sentEntityKey) {
        setDraft("");
      }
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
      <RecipientSelector
        agents={agents}
        master={master}
        value={selectedTo}
        isExplicit={isExplicit}
        onChange={setUserTo}
        disabled={busy || disabled}
      />
      <div className="flex items-end gap-1.5">
        <textarea
          ref={inputRef}
          rows={2}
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
          className="min-h-[52px] max-h-[180px] flex-1 resize-none rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-xs leading-relaxed text-zinc-100 placeholder-zinc-500 outline-none transition focus:border-sky-500/70"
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
