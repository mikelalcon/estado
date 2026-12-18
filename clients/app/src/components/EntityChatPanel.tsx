import { createContext, useContext, useEffect, useMemo, useRef, useState } from "react";
import { Bot, Loader2, MessageSquare, Send } from "lucide-react";
import { buildParticipantThemeMap, participantTheme } from "../lib/chatColors";
import {
  buildMentionCandidates,
  formatRelativeTime,
  type MentionCandidate,
} from "../lib/workflow";
import type { EstadoTransport } from "../transport/types";
import { MarkdownText } from "./MarkdownText";
import { VoiceMicButton } from "./VoiceMicButton";
import type {
  AgentRosterEntry,
  EntityKind,
  Message,
  Principal,
  Thread,
} from "../types/estado";

export const ThreadReadContext = createContext<
  ((threadId: string) => void) | null
>(null);

interface EntityChatPanelProps {
  transport: EstadoTransport;
  projectId: string;
  entityKind: EntityKind;
  entityId: string;
  entityLabel: string;
  currentPrincipal: Principal;
  agents: AgentRosterEntry[];
  liveTick?: number;
  compact?: boolean;
  onMessageSent?: () => void;
}

export function EntityChatPanel({
  transport,
  projectId,
  entityKind,
  entityId,
  entityLabel,
  currentPrincipal,
  agents,
  liveTick = 0,
  compact = false,
  onMessageSent,
}: EntityChatPanelProps) {
  const [thread, setThread] = useState<Thread | null>(null);
  const [messages, setMessages] = useState<Message[]>([]);
  const [loading, setLoading] = useState(true);
  const [draft, setDraft] = useState("");
  const [mentionQuery, setMentionQuery] = useState<string | null>(null);
  const [mentionIndex, setMentionIndex] = useState(0);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const endRef = useRef<HTMLDivElement>(null);
  const markThreadRead = useContext(ThreadReadContext);

  useEffect(() => {
    let cancelled = false;
    setLoading(true);
    setError(null);
    void (async () => {
      try {
        const th = await transport.ensureEntityThread(
          projectId,
          entityKind,
          entityId,
        );
        if (cancelled) return;
        setThread(th);
        const msgs = await transport.listMessages(projectId, th.id);
        if (cancelled) return;
        setMessages(msgs);
      } catch (err) {
        if (!cancelled) {
          setError(
            err instanceof Error ? err.message : "Failed to load entity chat",
          );
        }
      } finally {
        if (!cancelled) setLoading(false);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [transport, projectId, entityKind, entityId]);

  useEffect(() => {
    if (!thread || liveTick === 0) return;
    void transport
      .listMessages(projectId, thread.id)
      .then((msgs) => setMessages(msgs))
      .catch(() => {});
  }, [transport, projectId, thread, liveTick]);

  // Viewing or receiving replies in an inline entity chat marks the exact same
  // underlying thread as read in Rooms (so unread badges clear in both places).
  useEffect(() => {
    if (!thread || loading) return;
    markThreadRead?.(thread.id);
  }, [thread, loading, messages.length, markThreadRead]);

  useEffect(() => {
    endRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [messages.length]);

  const principalLabelById = useMemo(() => {
    const map = new Map<string, string>();
    map.set(currentPrincipal.id, `@${currentPrincipal.handle}`);
    for (const a of agents) {
      map.set(a.principal_id, `@${a.handle}`);
    }
    return map;
  }, [agents, currentPrincipal]);

  const agentPrincipalIds = useMemo(
    () => new Set(agents.map((a) => a.principal_id)),
    [agents],
  );

  const themeByPrincipalId = useMemo(
    () =>
      buildParticipantThemeMap(
        [
          ...agents.map((a) => a.principal_id),
          ...messages.map((m) => m.author_principal_id),
        ],
        currentPrincipal.id,
      ),
    [agents, messages, currentPrincipal.id],
  );

  const mentionCandidates: MentionCandidate[] = useMemo(() => {
    if (mentionQuery === null) return [];
    return buildMentionCandidates(mentionQuery, agents, [
      {
        handle: currentPrincipal.handle,
        display_name: currentPrincipal.display_name,
      },
    ]).slice(0, 6);
  }, [mentionQuery, agents, currentPrincipal]);

  const activeMentionIndex =
    mentionCandidates.length > 0
      ? Math.min(mentionIndex, mentionCandidates.length - 1)
      : 0;

  const handleDraftChange = (val: string) => {
    setDraft(val);
    const match = val.match(/(?:^|\s)@([a-zA-Z0-9_/-]*)$/);
    setMentionQuery(match ? match[1] : null);
    setMentionIndex(0);
  };

  const insertMention = (token: string) => {
    setDraft((prev) => prev.replace(/(^|\s)@[a-zA-Z0-9_/-]*$/, `$1${token} `));
    setMentionQuery(null);
    setMentionIndex(0);
  };

  const handleSend = async (e: React.FormEvent) => {
    e.preventDefault();
    const body = draft.trim();
    if (!body || !thread) return;
    setSending(true);
    setError(null);
    try {
      await transport.postMessage(projectId, thread.id, body);
      setDraft("");
      setMentionQuery(null);
      const msgs = await transport.listMessages(projectId, thread.id);
      setMessages(msgs);
      onMessageSent?.();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to send message");
    } finally {
      setSending(false);
    }
  };

  return (
    <div className="rounded-lg border border-zinc-800/90 bg-zinc-950/80">
      <div className="flex items-center justify-between border-b border-zinc-800/80 px-3 py-2">
        <span className="inline-flex items-center gap-1.5 text-[11px] font-medium text-zinc-300">
          <MessageSquare className="h-3.5 w-3.5 text-indigo-400" />
          Chat on {entityLabel}
          {messages.length > 0 && (
            <span className="rounded-full bg-zinc-800 px-1.5 py-0.2 font-mono text-[10px] text-zinc-400 tabular-nums">
              {messages.length}
            </span>
          )}
        </span>
        <span className="text-[10px] text-zinc-500">
          Mention <span className="font-mono text-zinc-400">@coordinator</span>{" "}
          or <span className="font-mono text-zinc-400">@agent</span>
        </span>
      </div>

      {error && (
        <div className="border-b border-rose-500/30 bg-rose-500/10 px-3 py-1.5 text-[11px] text-rose-200">
          {error}
        </div>
      )}

      <div
        className={`space-y-2 overflow-y-auto px-3 py-2.5 ${
          compact ? "max-h-48" : "max-h-72"
        }`}
      >
        {loading ? (
          <div className="flex items-center gap-2 py-4 text-xs text-zinc-500">
            <Loader2 className="h-3.5 w-3.5 animate-spin" />
            Loading thread...
          </div>
        ) : messages.length === 0 ? (
          <div className="py-3 text-center text-[11px] text-zinc-500">
            No messages on {entityLabel} yet. Start a discussion or{" "}
            <span className="font-mono text-zinc-400">@mention</span> an agent.
          </div>
        ) : (
          messages.map((msg) => {
            const author =
              (msg.author_principal_id &&
                principalLabelById.get(msg.author_principal_id)) ||
              "system";
            const isSelf = msg.author_principal_id === currentPrincipal.id;
            const isAgent =
              !isSelf &&
              msg.author_principal_id !== null &&
              (agentPrincipalIds.has(msg.author_principal_id) ||
                author.includes("/"));
            const theme = participantTheme(
              msg.author_principal_id,
              currentPrincipal.id,
              themeByPrincipalId,
            );
            return (
              <div
                key={msg.id}
                className={`rounded-md border px-2.5 py-2 ${theme.card}`}
              >
                <div className="flex items-center gap-1.5">
                  <span
                    className={`inline-flex items-center gap-1 font-mono text-[11px] font-semibold ${theme.handle}`}
                  >
                    {isAgent && (
                      <Bot
                        className="h-3.5 w-3.5 shrink-0"
                        aria-label="Agent"
                      />
                    )}
                    <span>{author}</span>
                  </span>
                  {isSelf && (
                    <span className="rounded bg-blue-500/20 px-1 py-0.2 text-[9px] font-medium uppercase tracking-wider text-blue-200">
                      you
                    </span>
                  )}
                  <span className="text-[10px] text-zinc-500 tabular-nums">
                    {formatRelativeTime(msg.created_at_ms)}
                  </span>
                </div>
                <MarkdownText
                  text={msg.body}
                  className={`mt-1 ${theme.body}`}
                />
              </div>
            );
          })
        )}
        <div ref={endRef} />
      </div>

      <div className="relative border-t border-zinc-800/80 p-2.5">
        {mentionQuery !== null && mentionCandidates.length > 0 && (
          <div className="absolute bottom-14 left-2.5 z-30 w-64 overflow-hidden rounded-lg border border-zinc-800 bg-zinc-950 shadow-2xl">
            <div className="flex items-center justify-between border-b border-zinc-800/80 px-2.5 py-1 text-[10px] uppercase tracking-wider text-zinc-500">
              <span>Mention</span>
              <span className="font-mono normal-case text-zinc-600">Tab</span>
            </div>
            <div className="divide-y divide-zinc-900">
              {mentionCandidates.map((cand, idx) => {
                const isActive = idx === activeMentionIndex;
                return (
                  <button
                    key={cand.token}
                    type="button"
                    onMouseEnter={() => setMentionIndex(idx)}
                    onMouseDown={(e) => {
                      e.preventDefault();
                      insertMention(cand.token);
                    }}
                    className={`flex w-full items-center justify-between px-2.5 py-1.5 text-left text-xs transition ${
                      isActive ? "bg-zinc-800/90" : "hover:bg-zinc-900"
                    }`}
                  >
                    <span className="font-mono text-emerald-300">
                      {cand.token}
                    </span>
                    <span className="truncate pl-2 text-[10px] text-zinc-500">
                      {cand.label}
                    </span>
                  </button>
                );
              })}
            </div>
          </div>
        )}
        <form onSubmit={handleSend} className="flex items-end gap-2">
          <textarea
            rows={2}
            value={draft}
            onChange={(e) => handleDraftChange(e.target.value)}
            onKeyDown={(e) => {
              const menuOpen =
                mentionQuery !== null && mentionCandidates.length > 0;
              if (menuOpen) {
                if (e.key === "ArrowDown") {
                  e.preventDefault();
                  setMentionIndex((i) => (i + 1) % mentionCandidates.length);
                  return;
                }
                if (e.key === "ArrowUp") {
                  e.preventDefault();
                  setMentionIndex(
                    (i) =>
                      (i - 1 + mentionCandidates.length) %
                      mentionCandidates.length,
                  );
                  return;
                }
                if (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey)) {
                  e.preventDefault();
                  insertMention(mentionCandidates[activeMentionIndex].token);
                  return;
                }
                if (e.key === "Escape") {
                  e.preventDefault();
                  setMentionQuery(null);
                  setMentionIndex(0);
                  return;
                }
              }
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                void handleSend(e);
              }
            }}
            placeholder={`Message ${entityLabel}... (Enter to send, @ to mention)`}
            className="min-h-[42px] max-h-28 flex-1 resize-y rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
          />
          <VoiceMicButton
            disabled={sending || !thread}
            className="h-[42px]"
            onTranscript={(text) =>
              setDraft((prev) =>
                prev.trim().length > 0 ? `${prev.trimEnd()} ${text}` : text,
              )
            }
          />
          <button
            type="submit"
            disabled={sending || !draft.trim() || !thread}
            className="inline-flex h-[42px] shrink-0 items-center gap-1 rounded-md bg-zinc-100 px-3 text-xs font-medium text-zinc-950 transition hover:bg-white disabled:opacity-40"
          >
            <Send className="h-3.5 w-3.5" />
          </button>
        </form>
      </div>
    </div>
  );
}
