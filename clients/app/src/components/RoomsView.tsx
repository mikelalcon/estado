import { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  ArrowLeft,
  ArrowUpRight,
  Bell,
  BellOff,
  Bot,
  CheckCircle2,
  Eye,
  Hash,
  Layers,
  MessageSquare,
  Plus,
  Send,
  Sparkles,
  Trash2,
  X,
} from "lucide-react";
import { useBackHandler } from "../lib/backStack";
import { buildParticipantThemeMap, participantTheme } from "../lib/chatColors";
import {
  ENTITY_THREADS_ROOM_ID,
  ENTITY_THREADS_ROOM_SLUG,
  isThreadNotFoundError,
  resolveTargetThreadInProject,
} from "../lib/inboxNav";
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
  Question,
  Room,
  Thread,
  ThreadSubscription,
} from "../types/estado";

export { ENTITY_THREADS_ROOM_ID, ENTITY_THREADS_ROOM_SLUG };

interface RoomsViewProps {
  transport: EstadoTransport;
  projectId: string;
  currentPrincipal: Principal;
  agents: AgentRosterEntry[];
  questions?: Question[];
  initialRoomSlug?: string | null;
  initialThreadId?: string | null;
  unreadByRoomId?: Record<string, number>;
  unreadByThreadId?: Record<string, number>;
  liveTick?: number;
  onMarkThreadRead?: (threadId: string) => void;
  onLocationChange?: (roomSlug: string | null, threadId: string | null) => void;
  onRefreshProject: () => Promise<void>;
}

function threadDisplayTitle(th: Thread): string {
  const trimmed = th.title?.trim();
  if (trimmed) return trimmed;
  if (th.entity_kind) {
    const label =
      th.entity_kind.charAt(0).toUpperCase() + th.entity_kind.slice(1);
    return `${label} discussion`;
  }
  return "Untitled thread";
}

export function RoomsView({
  transport,
  projectId,
  currentPrincipal,
  agents,
  questions = [],
  initialRoomSlug,
  initialThreadId,
  unreadByRoomId = {},
  unreadByThreadId = {},
  liveTick = 0,
  onMarkThreadRead,
  onLocationChange,
  onRefreshProject,
}: RoomsViewProps) {
  const [rooms, setRooms] = useState<Room[]>([]);
  const [roomsLoaded, setRoomsLoaded] = useState(false);
  const [selectedRoomId, setSelectedRoomId] = useState<string | null>(null);
  const [threads, setThreads] = useState<Thread[]>([]);
  const [threadsLoaded, setThreadsLoaded] = useState(false);
  const [selectedThreadId, setSelectedThreadId] = useState<string | null>(
    initialThreadId ?? null,
  );
  const [messages, setMessages] = useState<Message[]>([]);
  const [subscriptions, setSubscriptions] = useState<ThreadSubscription[]>([]);
  const threadLoadSeqRef = useRef(0);
  const detailLoadSeqRef = useRef(0);
  const resolvedInitialThreadRef = useRef<string | null>(null);

  // Composer + @mention autocomplete
  const [draft, setDraft] = useState("");
  const [mentionQuery, setMentionQuery] = useState<string | null>(null);
  const [mentionIndex, setMentionIndex] = useState(0);
  const [sending, setSending] = useState(false);

  // Create room / thread forms
  const [showNewRoom, setShowNewRoom] = useState(false);
  const [newRoomName, setNewRoomName] = useState("");
  const [newRoomWatch, setNewRoomWatch] = useState(false);
  const [newThreadTitle, setNewThreadTitle] = useState("");
  const [creatingRoom, setCreatingRoom] = useState(false);
  const [creatingThread, setCreatingThread] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // Promote message popover
  const [promoteMsgId, setPromoteMsgId] = useState<string | null>(null);
  const [promoteKind, setPromoteKind] = useState<EntityKind>("task");
  const [promoteTitle, setPromoteTitle] = useState("");
  const [mobileShowThread, setMobileShowThread] = useState<boolean>(
    Boolean(initialThreadId),
  );

  useBackHandler(mobileShowThread, () => setMobileShowThread(false));
  useBackHandler(showNewRoom, () => setShowNewRoom(false));
  useBackHandler(promoteMsgId !== null, () => setPromoteMsgId(null));

  const messagesEndRef = useRef<HTMLDivElement>(null);

  const loadRooms = async () => {
    try {
      const list = await transport.listRooms(projectId);
      setRooms(list);
      if (
        initialRoomSlug === ENTITY_THREADS_ROOM_SLUG ||
        initialRoomSlug === ENTITY_THREADS_ROOM_ID
      ) {
        setSelectedRoomId(ENTITY_THREADS_ROOM_ID);
      } else if (
        initialRoomSlug &&
        list.some((r) => r.slug === initialRoomSlug || r.id === initialRoomSlug)
      ) {
        const matched = list.find(
          (r) => r.slug === initialRoomSlug || r.id === initialRoomSlug,
        )!;
        setSelectedRoomId(matched.id);
      } else if (selectedRoomId === ENTITY_THREADS_ROOM_ID) {
        // Keep the Tasks & Items view selected across refreshes
      } else if (list.length === 0) {
        setSelectedRoomId(ENTITY_THREADS_ROOM_ID);
      } else if (!selectedRoomId || !list.some((r) => r.id === selectedRoomId)) {
        setSelectedRoomId(list[0].id);
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load rooms");
    } finally {
      setRoomsLoaded(true);
    }
  };

  const loadThreads = async (
    roomId: string | null,
    opts?: { preferredThreadId?: string; isBackgroundRefresh?: boolean },
  ) => {
    if (!roomId) {
      setThreads([]);
      setSelectedThreadId(null);
      setThreadsLoaded(true);
      return;
    }
    if (!opts?.isBackgroundRefresh) {
      setThreadsLoaded(false);
    }
    const seq = ++threadLoadSeqRef.current;
    try {
      const isEntityBucket = roomId === ENTITY_THREADS_ROOM_ID;
      const rawList = await transport.listThreads(
        projectId,
        isEntityBucket ? undefined : roomId,
      );
      if (seq !== threadLoadSeqRef.current) return;
      const list = isEntityBucket
        ? rawList.filter((t) => t.scope_kind === "entity" || t.room_id === null)
        : rawList.filter((t) => t.room_id === roomId);

      const pendingInitial =
        initialThreadId && resolvedInitialThreadRef.current !== initialThreadId
          ? initialThreadId
          : null;

      if (pendingInitial && !list.some((t) => t.id === pendingInitial)) {
        const allThreads = isEntityBucket
          ? rawList
          : await transport.listThreads(projectId).catch(() => rawList);
        if (seq !== threadLoadSeqRef.current) return;
        const lookup = resolveTargetThreadInProject({
          initialThreadId: pendingInitial,
          currentRoomThreads: list,
          allProjectThreads: allThreads,
        });
        if (lookup.status === "switch_room" && lookup.roomId !== roomId) {
          setSelectedRoomId(lookup.roomId);
          setSelectedThreadId(lookup.threadId);
          return;
        }
        if (lookup.status === "missing") {
          resolvedInitialThreadRef.current = pendingInitial;
          setThreads(list);
          setSelectedThreadId(lookup.fallbackThreadId);
          setMobileShowThread(false);
          setMessages([]);
          setSubscriptions([]);
          setError(null);
          setThreadsLoaded(true);
          return;
        }
      }

      setThreads(list);
      if (opts?.preferredThreadId && list.some((t) => t.id === opts.preferredThreadId)) {
        setSelectedThreadId(opts.preferredThreadId);
      } else if (pendingInitial && list.some((t) => t.id === pendingInitial)) {
        resolvedInitialThreadRef.current = pendingInitial;
        setSelectedThreadId(pendingInitial);
      } else if (
        !selectedThreadId ||
        !list.some((t) => t.id === selectedThreadId)
      ) {
        const nextId = list[0]?.id ?? null;
        setSelectedThreadId(nextId);
        if (!nextId) {
          setMobileShowThread(false);
        }
      }
      setThreadsLoaded(true);
    } catch (err) {
      if (seq !== threadLoadSeqRef.current) return;
      setError(err instanceof Error ? err.message : "Failed to load threads");
      setThreadsLoaded(true);
    }
  };

  const recoverMissingThread = (threadId: string) => {
    const fallback = threads.find((t) => t.id !== threadId)?.id ?? null;
    setSelectedThreadId((cur) => (cur === threadId ? fallback : cur));
    if (!fallback) {
      setMobileShowThread(false);
    }
    setMessages([]);
    setSubscriptions([]);
    setError(null);
    if (selectedRoomId) {
      void loadThreads(selectedRoomId, { isBackgroundRefresh: true });
    }
  };

  const loadThreadDetails = async (threadId: string) => {
    const seq = ++detailLoadSeqRef.current;
    try {
      const [msgs, subs] = await Promise.all([
        transport.listMessages(projectId, threadId),
        transport.listThreadSubscriptions(projectId, threadId),
      ]);
      if (seq !== detailLoadSeqRef.current) return;
      setMessages(msgs);
      setSubscriptions(subs);
      setError(null);
    } catch (err) {
      if (seq !== detailLoadSeqRef.current) return;
      const msg =
        err instanceof Error ? err.message : "Failed to load thread messages";
      if (isThreadNotFoundError(msg)) {
        // Stale or deleted thread ID (e.g. from another project or deleted tab) — recover cleanly.
        recoverMissingThread(threadId);
        return;
      }
      setError(msg);
    }
  };

  useEffect(() => {
    threadLoadSeqRef.current += 1;
    detailLoadSeqRef.current += 1;
    resolvedInitialThreadRef.current = null;
    setRoomsLoaded(false);
    setThreadsLoaded(false);
    setSelectedRoomId(null);
    setSelectedThreadId(null);
    setThreads([]);
    setMessages([]);
    setSubscriptions([]);
    setError(null);
    void loadRooms();
  }, [projectId, transport]);

  useEffect(() => {
    if (!roomsLoaded || !selectedRoomId) return;
    void loadThreads(selectedRoomId);
  }, [projectId, roomsLoaded, selectedRoomId, transport]);

  useEffect(() => {
    if (!initialRoomSlug) return;
    if (
      initialRoomSlug === ENTITY_THREADS_ROOM_SLUG ||
      initialRoomSlug === ENTITY_THREADS_ROOM_ID
    ) {
      if (selectedRoomId !== ENTITY_THREADS_ROOM_ID) {
        setSelectedRoomId(ENTITY_THREADS_ROOM_ID);
      }
      return;
    }
    if (rooms.length > 0) {
      const matched = rooms.find(
        (r) => r.slug === initialRoomSlug || r.id === initialRoomSlug,
      );
      if (matched && matched.id !== selectedRoomId) {
        setSelectedRoomId(matched.id);
      }
    }
  }, [initialRoomSlug, rooms]);

  useEffect(() => {
    if (initialThreadId && resolvedInitialThreadRef.current !== initialThreadId) {
      setSelectedThreadId(initialThreadId);
      setMobileShowThread(true);
      if (roomsLoaded && selectedRoomId) {
        void loadThreads(selectedRoomId);
      }
    }
  }, [initialThreadId]);

  // Keep parent URL synced with active room slug & thread ID
  useEffect(() => {
    if (!onLocationChange || !roomsLoaded || !threadsLoaded) return;
    if (selectedRoomId === ENTITY_THREADS_ROOM_ID) {
      onLocationChange(ENTITY_THREADS_ROOM_SLUG, selectedThreadId);
      return;
    }
    const activeRoom = rooms.find((r) => r.id === selectedRoomId) ?? null;
    if (!activeRoom && selectedRoomId !== null) return;
    onLocationChange(activeRoom?.slug ?? null, selectedThreadId);
  }, [rooms, roomsLoaded, threadsLoaded, selectedRoomId, selectedThreadId]);

  const activeThreadUnread = selectedThreadId
    ? (unreadByThreadId[selectedThreadId] ?? 0)
    : 0;

  useEffect(() => {
    if (
      !roomsLoaded ||
      !threadsLoaded ||
      !selectedThreadId ||
      !threads.some((t) => t.id === selectedThreadId)
    ) {
      if (!selectedThreadId) {
        setMessages([]);
        setSubscriptions([]);
      }
      return;
    }
    void loadThreadDetails(selectedThreadId);
  }, [projectId, roomsLoaded, threadsLoaded, threads, selectedThreadId, transport, liveTick]);

  // Clear unread count immediately whenever the active thread has unread items (including live SSE arrivals)
  useEffect(() => {
    if (selectedThreadId && activeThreadUnread > 0) {
      onMarkThreadRead?.(selectedThreadId);
    }
  }, [selectedThreadId, activeThreadUnread, onMarkThreadRead]);

  // Also refresh thread list live when new room messages arrive over SSE
  useEffect(() => {
    if (liveTick > 0 && roomsLoaded && selectedRoomId) {
      void loadThreads(selectedRoomId, { isBackgroundRefresh: true });
    }
  }, [liveTick]);

  const handleArchiveRoom = async (room: Room) => {
    if (room.slug === "general") return;
    if (!window.confirm(`Archive room #${room.name}?`)) return;
    setError(null);
    try {
      await transport.archiveRoom(projectId, room.id);
      if (selectedRoomId === room.id) {
        setSelectedRoomId(null);
        setSelectedThreadId(null);
      }
      await loadRooms();
      await onRefreshProject();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to archive room");
    }
  };

  const handleDeleteThread = async (th: Thread) => {
    const label = threadDisplayTitle(th);
    if (!window.confirm(`Delete thread "${label}" and its messages?`)) return;
    setError(null);
    try {
      await transport.deleteThread(projectId, th.id);
      if (selectedThreadId === th.id) {
        setSelectedThreadId(null);
      }
      await loadThreads(selectedRoomId);
      await onRefreshProject();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to delete thread");
    }
  };

  // Auto-scroll to latest message
  useEffect(() => {
    messagesEndRef.current?.scrollIntoView({ behavior: "smooth" });
  }, [messages.length, selectedThreadId]);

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

  const subscribedAgents = useMemo(() => {
    const subIds = new Set(
      subscriptions
        .filter((s) => s.state === "subscribed")
        .map((s) => s.principal_id),
    );
    return agents.filter((a) => subIds.has(a.principal_id));
  }, [agents, subscriptions]);

  const questionsById = useMemo(() => {
    const map = new Map<string, Question>();
    for (const q of questions) map.set(q.id, q);
    return map;
  }, [questions]);

  const mySub = subscriptions.find(
    (s) => s.principal_id === currentPrincipal.id,
  );
  const amSubscribed = !mySub || mySub.state === "subscribed";

  const mentionCandidates: MentionCandidate[] = useMemo(() => {
    if (mentionQuery === null) return [];
    return buildMentionCandidates(mentionQuery, agents, [
      {
        handle: currentPrincipal.handle,
        display_name: currentPrincipal.display_name,
      },
    ]);
  }, [mentionQuery, agents, currentPrincipal]);

  const activeMentionIndex =
    mentionCandidates.length > 0
      ? Math.min(mentionIndex, mentionCandidates.length - 1)
      : 0;

  const handleDraftChange = (val: string) => {
    setDraft(val);
    const match = val.match(/(?:^|\s)@([a-zA-Z0-9/_-]*)$/);
    setMentionQuery(match ? match[1] : null);
    setMentionIndex(0);
  };

  const insertMention = (cand: MentionCandidate) => {
    setDraft((prev) =>
      prev.replace(/(^|\s)@[a-zA-Z0-9/_-]*$/, `$1${cand.token} `),
    );
    setMentionQuery(null);
    setMentionIndex(0);
  };

  const handleSend = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!selectedThreadId || !draft.trim()) return;
    setSending(true);
    setError(null);
    try {
      await transport.postMessage(projectId, selectedThreadId, draft.trim());
      setDraft("");
      setMentionQuery(null);
      await loadThreadDetails(selectedThreadId);
    } catch (err) {
      const msg = err instanceof Error ? err.message : "Failed to send message";
      if (isThreadNotFoundError(msg)) {
        recoverMissingThread(selectedThreadId);
        return;
      }
      setError(msg);
    } finally {
      setSending(false);
    }
  };

  const handleCreateRoom = async (e: React.FormEvent) => {
    e.preventDefault();
    const clean = newRoomName.trim();
    if (!clean) return;
    const slug = clean
      .toLowerCase()
      .replace(/[^a-z0-9-]+/g, "-")
      .replace(/^-|-$/g, "");
    setCreatingRoom(true);
    setError(null);
    try {
      const created = await transport.createRoom(projectId, {
        slug: slug || "room",
        name: clean,
        coordinator_watch: newRoomWatch,
      });
      setNewRoomName("");
      setNewRoomWatch(false);
      setShowNewRoom(false);
      await loadRooms();
      setSelectedRoomId(created.id);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to create room");
    } finally {
      setCreatingRoom(false);
    }
  };

  const handleCreateThread = async (e: React.FormEvent) => {
    e.preventDefault();
    if (
      !selectedRoomId ||
      selectedRoomId === ENTITY_THREADS_ROOM_ID ||
      !newThreadTitle.trim()
    ) {
      return;
    }
    setCreatingThread(true);
    setError(null);
    try {
      const created = await transport.createRoomThread(
        projectId,
        selectedRoomId,
        newThreadTitle.trim(),
      );
      setNewThreadTitle("");
      await loadThreads(selectedRoomId, {
        preferredThreadId: created.id,
        isBackgroundRefresh: true,
      });
      setMobileShowThread(true);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to create thread");
    } finally {
      setCreatingThread(false);
    }
  };

  const handleToggleMySub = async () => {
    if (!selectedThreadId) return;
    setError(null);
    try {
      await transport.updateThreadSubscription(
        projectId,
        selectedThreadId,
        amSubscribed ? "muted" : "subscribed",
      );
      await loadThreadDetails(selectedThreadId);
    } catch (err) {
      const msg =
        err instanceof Error ? err.message : "Failed to update subscription";
      if (isThreadNotFoundError(msg)) {
        recoverMissingThread(selectedThreadId);
        return;
      }
      setError(msg);
    }
  };

  const handlePromote = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!promoteMsgId || !promoteTitle.trim()) return;
    setError(null);
    try {
      await transport.promoteMessage(
        projectId,
        promoteMsgId,
        promoteKind,
        promoteTitle.trim(),
      );
      setPromoteMsgId(null);
      setPromoteTitle("");
      if (selectedThreadId) await loadThreadDetails(selectedThreadId);
      await onRefreshProject();
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to promote message",
      );
    }
  };

  const activeThread = threads.find((t) => t.id === selectedThreadId) ?? null;

  return (
    <div className="flex h-full min-h-0 overflow-hidden">
      {/* Left Rail: Rooms & Threads (full-width on mobile when list is shown) */}
      <aside
        className={`${
          mobileShowThread ? "hidden md:flex" : "flex w-full md:w-64"
        } shrink-0 flex-col border-r border-zinc-800/80 bg-zinc-950/80`}
      >
        {/* Rooms List */}
        <div className="border-b border-zinc-800/80 p-3">
          <div className="mb-2 flex items-center justify-between">
            <span className="text-[10px] font-medium uppercase tracking-wider text-zinc-500">
              Rooms
            </span>
            <button
              type="button"
              onClick={() => setShowNewRoom((v) => !v)}
              className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-900 px-1.5 py-0.5 text-[10px] font-medium text-zinc-300 transition hover:border-zinc-700 hover:text-zinc-100"
              title="Create a new room"
            >
              <Plus className="h-3 w-3" />
              Room
            </button>
          </div>

          {showNewRoom && (
            <form
              onSubmit={handleCreateRoom}
              className="mb-2 space-y-2 rounded-md border border-zinc-800 bg-zinc-900/70 p-2"
            >
              <input
                type="text"
                required
                autoFocus
                value={newRoomName}
                onChange={(e) => setNewRoomName(e.target.value)}
                placeholder="Room name (e.g. architecture)"
                className="w-full rounded border border-zinc-800 bg-zinc-950 px-2 py-1 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
              />
              <label className="flex cursor-pointer items-center gap-1.5 text-[11px] text-zinc-400">
                <input
                  type="checkbox"
                  checked={newRoomWatch}
                  onChange={(e) => setNewRoomWatch(e.target.checked)}
                />
                coordinator_watch
              </label>
              <button
                type="submit"
                disabled={creatingRoom || !newRoomName.trim()}
                className="w-full rounded bg-zinc-100 py-1 text-[11px] font-medium text-zinc-950 hover:bg-white disabled:opacity-50"
              >
                {creatingRoom ? "Creating..." : "Create Room"}
              </button>
            </form>
          )}

          <div className="space-y-0.5">
            {rooms.map((room) => (
              <div
                key={room.id}
                className={`group flex w-full items-center justify-between gap-1 rounded-md px-2 py-1.5 text-left text-xs transition ${
                  selectedRoomId === room.id
                    ? "bg-zinc-900 font-medium text-zinc-100"
                    : "text-zinc-400 hover:bg-zinc-900/50 hover:text-zinc-200"
                }`}
              >
                <button
                  type="button"
                  onClick={() => setSelectedRoomId(room.id)}
                  className="flex min-w-0 flex-1 items-center gap-1.5 text-left"
                >
                  <Hash className="h-3.5 w-3.5 shrink-0 text-zinc-500" />
                  <span className="truncate">{room.name}</span>
                </button>
                <span className="flex shrink-0 items-center gap-1">
                  {(unreadByRoomId[room.id] ?? 0) > 0 && (
                    <span className="rounded-full bg-amber-500/20 px-1.5 py-0.2 font-mono text-[10px] font-medium text-amber-300 tabular-nums">
                      {unreadByRoomId[room.id]}
                    </span>
                  )}
                  {room.coordinator_watch && (
                    <span
                      title="Coordinator auto-watches new threads in this room"
                      className="inline-flex items-center gap-0.5 rounded border border-indigo-500/30 bg-indigo-500/10 px-1 py-0.2 text-[9px] text-indigo-300"
                    >
                      <Eye className="h-2.5 w-2.5" />
                      watch
                    </span>
                  )}
                  {room.slug !== "general" && (
                    <button
                      type="button"
                      onClick={(e) => {
                        e.stopPropagation();
                        void handleArchiveRoom(room);
                      }}
                      title={`Archive #${room.name}`}
                      className="rounded p-0.5 text-zinc-500 opacity-0 transition hover:bg-rose-500/15 hover:text-rose-300 group-hover:opacity-100"
                    >
                      <Trash2 className="h-3 w-3" />
                    </button>
                  )}
                </span>
              </div>
            ))}
            <div className="mt-2 border-t border-zinc-800/70 pt-2">
              <button
                type="button"
                onClick={() => setSelectedRoomId(ENTITY_THREADS_ROOM_ID)}
                className={`flex w-full items-center justify-between gap-1.5 rounded-md px-2 py-1.5 text-left text-xs transition ${
                  selectedRoomId === ENTITY_THREADS_ROOM_ID
                    ? "bg-zinc-900 font-medium text-zinc-100"
                    : "text-zinc-400 hover:bg-zinc-900/50 hover:text-zinc-200"
                }`}
              >
                <span className="flex min-w-0 items-center gap-1.5">
                  <Layers className="h-3.5 w-3.5 shrink-0 text-indigo-400" />
                  <span className="truncate">Tasks &amp; Items</span>
                </span>
                {(unreadByRoomId[ENTITY_THREADS_ROOM_ID] ?? 0) > 0 && (
                  <span className="shrink-0 rounded-full bg-amber-500/20 px-1.5 py-0.2 font-mono text-[10px] font-medium text-amber-300 tabular-nums">
                    {unreadByRoomId[ENTITY_THREADS_ROOM_ID]}
                  </span>
                )}
              </button>
            </div>
          </div>
        </div>

        {/* Threads List */}
        <div className="flex min-h-0 flex-1 flex-col p-3">
          <div className="mb-2 text-[10px] font-medium uppercase tracking-wider text-zinc-500">
            {selectedRoomId === ENTITY_THREADS_ROOM_ID
              ? "Task & Item Chats"
              : "Threads"}
          </div>
          {selectedRoomId && selectedRoomId !== ENTITY_THREADS_ROOM_ID && (
            <form onSubmit={handleCreateThread} className="mb-2 flex gap-1.5">
              <input
                type="text"
                value={newThreadTitle}
                onChange={(e) => setNewThreadTitle(e.target.value)}
                placeholder="New thread title..."
                className="min-w-0 flex-1 rounded-md border border-zinc-800 bg-zinc-900/60 px-2 py-1 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-700 focus:outline-none"
              />
              <button
                type="submit"
                disabled={creatingThread || !newThreadTitle.trim()}
                className="inline-flex shrink-0 items-center gap-0.5 rounded-md bg-zinc-100 px-2 py-1 text-[11px] font-medium text-zinc-950 transition hover:bg-white disabled:opacity-40"
              >
                <Plus className="h-3 w-3" />
                Create
              </button>
            </form>
          )}
          <div className="flex-1 space-y-1 overflow-y-auto">
            {threads.map((th) => {
              const linkedQuestion =
                th.entity_kind === "question" && th.entity_id
                  ? questionsById.get(th.entity_id) ?? null
                  : null;
              const isQuestionResolved =
                linkedQuestion !== null &&
                (linkedQuestion.state === "answered" ||
                  linkedQuestion.state === "retired");
              return (
              <div
                key={th.id}
                className={`group flex w-full items-start justify-between gap-1 rounded-md px-2 py-1.5 transition ${
                  selectedThreadId === th.id
                    ? "bg-zinc-900 text-zinc-100"
                    : "text-zinc-400 hover:bg-zinc-900/40 hover:text-zinc-200"
                }`}
              >
                <button
                  type="button"
                  onClick={() => {
                    setSelectedThreadId(th.id);
                    setMobileShowThread(true);
                  }}
                  className="min-w-0 flex-1 text-left"
                >
                  <div className="flex items-center justify-between gap-1.5 text-xs font-medium">
                    <span className="flex min-w-0 items-center gap-1.5">
                      {isQuestionResolved ? (
                        <CheckCircle2 className="h-3 w-3 shrink-0 text-emerald-400" />
                      ) : (
                        <MessageSquare className="h-3 w-3 shrink-0 text-zinc-500" />
                      )}
                      <span className="truncate">{threadDisplayTitle(th)}</span>
                    </span>
                    <span className="flex shrink-0 items-center gap-1">
                      {isQuestionResolved && (
                        <span className="rounded border border-emerald-500/35 bg-emerald-500/15 px-1 py-0.2 text-[9px] font-medium text-emerald-300">
                          Resolved
                        </span>
                      )}
                      {(unreadByThreadId[th.id] ?? 0) > 0 && (
                        <span className="rounded-full bg-amber-500/20 px-1.5 py-0.2 font-mono text-[10px] text-amber-300 tabular-nums">
                          {unreadByThreadId[th.id]}
                        </span>
                      )}
                    </span>
                  </div>
                  <div className="mt-0.5 pl-4 text-[10px] text-zinc-500">
                    {th.last_message_at_ms
                      ? formatRelativeTime(th.last_message_at_ms)
                      : "New thread"}
                  </div>
                </button>
                <button
                  type="button"
                  onClick={(e) => {
                    e.stopPropagation();
                    void handleDeleteThread(th);
                  }}
                  title={`Delete thread "${threadDisplayTitle(th)}"`}
                  className="mt-0.5 shrink-0 rounded p-0.5 text-zinc-500 opacity-0 transition hover:bg-rose-500/15 hover:text-rose-300 group-hover:opacity-100"
                >
                  <Trash2 className="h-3 w-3" />
                </button>
              </div>
              );
            })}
          </div>
        </div>
      </aside>

      {/* Main Thread Pane (full-width on mobile when a thread is opened) */}
      <div
        className={`${
          mobileShowThread ? "flex" : "hidden md:flex"
        } min-w-0 flex-1 flex-col bg-zinc-950`}
      >
        {error && (
          <div className="mx-4 mt-3 flex shrink-0 items-center justify-between gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
            <span className="flex items-center gap-2">
              <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
              {error}
            </span>
            <button
              type="button"
              onClick={() => setError(null)}
              className="rounded p-0.5 text-rose-300 hover:text-rose-100"
            >
              <X className="h-3.5 w-3.5" />
            </button>
          </div>
        )}
        {activeThread ? (
          <>
            {/* Thread Header + Subscribed-Agent Transparency Strip */}
            <div className="border-b border-zinc-800/80 bg-zinc-950/90 px-4 py-2.5">
              <div className="flex items-center justify-between gap-2">
                <div className="flex min-w-0 items-center gap-2">
                  <button
                    type="button"
                    onClick={() => setMobileShowThread(false)}
                    aria-label="Back to rooms and threads"
                    className="inline-flex min-h-[38px] min-w-[38px] shrink-0 items-center justify-center rounded-md border border-zinc-800 bg-zinc-900 text-zinc-300 md:hidden"
                  >
                    <ArrowLeft className="h-4 w-4" />
                  </button>
                  <h2 className="truncate text-xs font-semibold text-zinc-100">
                    {threadDisplayTitle(activeThread)}
                  </h2>
                  {activeThread.entity_kind === "question" &&
                    activeThread.entity_id &&
                    (() => {
                      const q = questionsById.get(activeThread.entity_id);
                      if (!q) return null;
                      if (q.state === "answered" || q.state === "retired") {
                        return (
                          <span className="inline-flex shrink-0 items-center gap-1 rounded border border-emerald-500/40 bg-emerald-500/15 px-1.5 py-0.5 text-[10px] font-semibold uppercase tracking-wide text-emerald-200">
                            <CheckCircle2 className="h-3 w-3 text-emerald-400" />
                            {q.state === "answered"
                              ? "Resolved · Answered"
                              : "Resolved · Retired"}
                          </span>
                        );
                      }
                      return (
                        <span className="shrink-0 rounded border border-zinc-700 bg-zinc-900 px-1.5 py-0.5 text-[10px] font-medium text-zinc-300">
                          Open
                        </span>
                      );
                    })()}
                </div>
                <button
                  type="button"
                  onClick={() => void handleToggleMySub()}
                  className="inline-flex shrink-0 items-center gap-1 rounded-md border border-zinc-800 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700"
                >
                  {amSubscribed ? (
                    <>
                      <Bell className="h-3 w-3 text-emerald-400" />
                      Subscribed
                    </>
                  ) : (
                    <>
                      <BellOff className="h-3 w-3 text-zinc-500" />
                      Muted
                    </>
                  )}
                </button>
              </div>

              {activeThread.entity_kind === "question" &&
                activeThread.entity_id &&
                (() => {
                  const q = questionsById.get(activeThread.entity_id);
                  if (!q || (q.state !== "answered" && q.state !== "retired")) {
                    return null;
                  }
                  const summary =
                    q.state === "answered"
                      ? q.answer_summary
                      : q.retire_reason;
                  return (
                    <div className="mt-2 flex flex-wrap items-center gap-2 rounded-md border border-emerald-500/35 bg-emerald-500/10 px-2.5 py-1.5 text-[11px] text-emerald-100">
                      <CheckCircle2 className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
                      <span className="font-medium text-emerald-200">
                        Question {q.state === "answered" ? "answered" : "retired"}
                      </span>
                      {summary && (
                        <span className="min-w-0 truncate text-emerald-100/90">
                          — {summary}
                        </span>
                      )}
                    </div>
                  );
                })()}

              {/* Subscribed-Agent Transparency Strip (78.7) */}
              <div className="mt-2 flex flex-wrap items-center gap-1.5 rounded-md border border-zinc-800/80 bg-zinc-900/50 px-2.5 py-1.5 text-[11px]">
                <span className="text-zinc-400">Listening in this thread:</span>
                {subscribedAgents.length > 0 ? (
                  subscribedAgents.map((a) => {
                    const chipTheme = participantTheme(
                      a.principal_id,
                      currentPrincipal.id,
                      themeByPrincipalId,
                    );
                    return (
                      <span
                        key={a.principal_id}
                        className={`rounded border px-1.5 py-0.2 font-mono text-[10px] ${chipTheme.chip}`}
                      >
                        @{a.handle}
                      </span>
                    );
                  })
                ) : (
                  <span className="font-mono text-[10px] text-zinc-500">
                    no agents
                  </span>
                )}
                <span className="text-zinc-500">
                  — other agents are NOT reading this room (mention{" "}
                  <span className="font-mono text-zinc-400">@agent</span> to invite).
                </span>
              </div>
            </div>

            {/* Messages Timeline */}
            <div className="flex-1 space-y-3 overflow-y-auto px-4 py-4">
              {messages.length === 0 && (
                <div className="py-10 text-center text-xs text-zinc-500">
                  No messages yet. Mention <span className="font-mono text-zinc-300">@coordinator</span> or an agent handle to pull them in.
                </div>
              )}

              {messages.map((msg) => {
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
                    className={`group rounded-lg border px-3.5 py-2.5 transition ${theme.card}`}
                  >
                    <div className="flex items-center justify-between gap-2">
                      <div className="flex items-center gap-2">
                        <span
                          className={`inline-flex items-center gap-1.5 font-mono text-xs font-semibold ${theme.handle}`}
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
                        {msg.promoted_to_kind && (
                          <span className="inline-flex items-center gap-1 rounded border border-indigo-500/35 bg-indigo-500/10 px-1.5 py-0.2 font-mono text-[10px] text-indigo-300">
                            <ArrowUpRight className="h-2.5 w-2.5" />
                            Promoted → {msg.promoted_to_kind}{" "}
                            {msg.promoted_to_id}
                          </span>
                        )}
                      </div>

                      {!msg.promoted_to_kind && (
                        <button
                          type="button"
                          onClick={() => {
                            setPromoteMsgId(msg.id);
                            setPromoteKind("task");
                            setPromoteTitle(msg.body.slice(0, 72));
                          }}
                          className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950 px-2 py-0.5 text-[10px] text-zinc-400 opacity-0 transition hover:border-indigo-500/40 hover:text-indigo-300 group-hover:opacity-100"
                        >
                          <Sparkles className="h-2.5 w-2.5" />
                          Promote
                        </button>
                      )}
                    </div>

                    <MarkdownText
                      text={msg.body}
                      className={`mt-1 ${theme.body}`}
                    />

                    {/* Inline 1-click Promote Popover */}
                    {promoteMsgId === msg.id && (
                      <form
                        onSubmit={handlePromote}
                        className="mt-2.5 flex flex-wrap items-center gap-2 rounded-md border border-indigo-500/30 bg-zinc-950 p-2"
                      >
                        <select
                          value={promoteKind}
                          onChange={(e) =>
                            setPromoteKind(e.target.value as EntityKind)
                          }
                          className="rounded border border-zinc-800 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-200"
                        >
                          <option value="task">Task</option>
                          <option value="question">Question (Q#)</option>
                          <option value="decision">Decision (D#)</option>
                          <option value="epic">Epic (E#)</option>
                        </select>
                        <input
                          type="text"
                          required
                          value={promoteTitle}
                          onChange={(e) => setPromoteTitle(e.target.value)}
                          placeholder="Canonical title..."
                          className="min-w-[160px] flex-1 rounded border border-zinc-800 bg-zinc-900 px-2 py-1 text-xs text-zinc-100 focus:outline-none"
                        />
                        <button
                          type="submit"
                          className="rounded bg-indigo-500 px-2.5 py-1 text-[11px] font-medium text-white hover:bg-indigo-400"
                        >
                          Promote
                        </button>
                        <button
                          type="button"
                          onClick={() => setPromoteMsgId(null)}
                          className="text-[11px] text-zinc-500 hover:text-zinc-300"
                        >
                          Cancel
                        </button>
                      </form>
                    )}
                  </div>
                );
              })}
              <div ref={messagesEndRef} />
            </div>

            {/* Composer with @mention shorthand autocomplete */}
            <div className="relative border-t border-zinc-800/80 bg-zinc-950 px-4 py-3">
              {mentionQuery !== null && mentionCandidates.length > 0 && (
                <div className="absolute bottom-16 left-4 z-30 w-72 overflow-hidden rounded-lg border border-zinc-800 bg-zinc-950 shadow-2xl">
                  <div className="flex items-center justify-between border-b border-zinc-800/80 px-2.5 py-1 text-[10px] uppercase tracking-wider text-zinc-500">
                    <span>Mention shorthand</span>
                    <span className="font-mono normal-case text-zinc-600">
                      Tab / ↑↓
                    </span>
                  </div>
                  <div className="max-h-44 overflow-y-auto divide-y divide-zinc-900">
                    {mentionCandidates.map((cand, idx) => {
                      const isActive = idx === activeMentionIndex;
                      return (
                        <button
                          key={cand.token}
                          type="button"
                          onMouseEnter={() => setMentionIndex(idx)}
                          onMouseDown={(e) => {
                            e.preventDefault();
                            insertMention(cand);
                          }}
                          className={`flex w-full items-center justify-between gap-2 px-2.5 py-1.5 text-left text-xs transition ${
                            isActive ? "bg-zinc-800/90" : "hover:bg-zinc-900"
                          }`}
                        >
                          <span className="font-mono text-indigo-300">
                            {cand.label}
                          </span>
                          <span className="truncate text-[10px] text-zinc-500">
                            {cand.detail}
                          </span>
                        </button>
                      );
                    })}
                  </div>
                </div>
              )}

              <form onSubmit={handleSend} className="flex items-center gap-2">
                <input
                  type="text"
                  value={draft}
                  onChange={(e) => handleDraftChange(e.target.value)}
                  onKeyDown={(e) => {
                    if (mentionQuery !== null && mentionCandidates.length > 0) {
                      if (e.key === "ArrowDown") {
                        e.preventDefault();
                        setMentionIndex(
                          (i) => (i + 1) % mentionCandidates.length,
                        );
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
                      if (e.key === "Tab" || e.key === "Enter") {
                        e.preventDefault();
                        insertMention(mentionCandidates[activeMentionIndex]);
                        return;
                      }
                      if (e.key === "Escape") {
                        e.preventDefault();
                        setMentionQuery(null);
                        setMentionIndex(0);
                      }
                    }
                  }}
                  placeholder="Write a message... Type @ for shorthand mentions (@agy-owl, @coordinator, @all)"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900/70 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-500 focus:border-zinc-600 focus:outline-none"
                />
                <VoiceMicButton
                  disabled={sending}
                  onTranscript={(text) =>
                    setDraft((prev) =>
                      prev.trim().length > 0 ? `${prev.trimEnd()} ${text}` : text,
                    )
                  }
                />
                <button
                  type="submit"
                  disabled={sending || !draft.trim()}
                  className="inline-flex shrink-0 items-center gap-1.5 rounded-lg bg-zinc-100 px-3.5 py-2 text-xs font-medium text-zinc-950 transition hover:bg-white disabled:opacity-40"
                >
                  <Send className="h-3.5 w-3.5" />
                  Send
                </button>
              </form>
            </div>
          </>
        ) : (
          <div className="flex flex-1 flex-col items-center justify-center p-6 text-center">
            {rooms.length === 0 ? (
              <div className="max-w-sm space-y-3 rounded-xl border border-dashed border-zinc-800 bg-zinc-900/20 p-6">
                <Hash className="mx-auto h-6 w-6 text-zinc-500" />
                <div className="text-sm font-medium text-zinc-200">
                  No rooms yet
                </div>
                <p className="text-xs text-zinc-500">
                  Create your first room (e.g. <span className="font-mono text-zinc-400">#general</span> or <span className="font-mono text-zinc-400">#architecture</span>) to start scoped threads with your agents.
                </p>
                <button
                  type="button"
                  onClick={() => setShowNewRoom(true)}
                  className="inline-flex items-center gap-1.5 rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white"
                >
                  <Plus className="h-3.5 w-3.5" />
                  Create First Room
                </button>
              </div>
            ) : (
              <div className="w-full max-w-md space-y-3 rounded-xl border border-dashed border-zinc-800 bg-zinc-900/20 p-6">
                <MessageSquare className="mx-auto h-6 w-6 text-zinc-500" />
                <div className="text-sm font-medium text-zinc-200">
                  Start a thread in{" "}
                  <span className="font-mono text-zinc-100">
                    #{rooms.find((r) => r.id === selectedRoomId)?.name ?? "room"}
                  </span>
                </div>
                <p className="text-xs text-zinc-500">
                  Threads are strictly scoped — only agents you{" "}
                  <span className="font-mono text-zinc-400">@mention</span> (or
                  coordinator if watch is enabled) read this thread.
                </p>
                {selectedRoomId && (
                  <form
                    onSubmit={handleCreateThread}
                    className="flex gap-2 pt-1"
                  >
                    <input
                      type="text"
                      value={newThreadTitle}
                      onChange={(e) => setNewThreadTitle(e.target.value)}
                      placeholder="Thread topic..."
                      className="min-w-0 flex-1 rounded-md border border-zinc-800 bg-zinc-950 px-3 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                    />
                    <button
                      type="submit"
                      disabled={creatingThread || !newThreadTitle.trim()}
                      className="inline-flex shrink-0 items-center gap-1 rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white disabled:opacity-40"
                    >
                      <Plus className="h-3.5 w-3.5" />
                      New Thread
                    </button>
                  </form>
                )}
              </div>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
