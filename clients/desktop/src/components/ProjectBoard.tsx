import { useEffect, useMemo, useRef, useState } from "react";
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Clock,
  Copy,
  Crown,
  Eye,
  EyeOff,
  FileText,
  GitCommitHorizontal,
  GitPullRequest,
  Globe,
  HelpCircle,
  Inbox,
  ListTodo,
  Lock,
  Menu,
  MessageSquare,
  Mic,
  Pencil,
  Radio,
  RefreshCw,
  Rows3,
  Scale,
  Send,
  Sparkles,
  Terminal,
  Timer,
  Turtle,
  Users,
  X,
  XCircle,
} from "lucide-react";
import { newIdempotencyKey, startVoiceInput } from "../api";
import { isSendKey, type AppSettings } from "../settings";
import type {
  AgentView,
  DrawerSelection,
  ProjectView,
  ResourceLockView,
  TaskView,
} from "../types";
import {
  agentColorStyle,
  buildTaskTree,
  countThreadTurns,
  drawerForTarget,
  expectBadge,
  findAgent,
  formatClock,
  formatTimestamp,
  isEditableTarget,
  liveWorkingSecs,
  messageBody,
  messageTarget,
  normalizeHandle,
  pickDeltaMeta,
  presenceMeta,
  priorityStyle,
  resolveRecipientAgent,
  sortQuestions,
  statusMeta,
  surenessStyle,
  syncTextareaHeight,
  targetLabel,
  undeliveredStatusLabel,
} from "../utils";
import { AgentBadge, RecipientSelector } from "./EntityThread";

interface ProjectBoardProps {
  serverName: string;
  view: ProjectView;
  fetchedAtMs: number;
  nowMs: number;
  loading: boolean;
  keyboardDisabled: boolean;
  settings: AppSettings;
  composerInputRef: React.RefObject<HTMLTextAreaElement | null>;
  onOpenSidebar: () => void;
  onUpdateSettings: (patch: Partial<AppSettings>) => void;
  onCycleTaskFilter: () => void;
  onRefresh: () => void;
  onCopyResume: (cmd: string, agent: string) => void;
  onOpenDrawer: (sel: DrawerSelection) => void;
  onQuickReply: (
    q: string,
    how: "ask" | "accept" | "reject" | "option",
    n?: number
  ) => Promise<void>;
  onSendMessage: (
    text: string,
    target?: string | null,
    projectIdOverride?: string,
    to?: string | null,
    idempotencyKey?: string
  ) => Promise<void>;
  onSetMaster: (handle: string, note?: string | null) => Promise<void>;
  onRenameProject: (name: string) => Promise<void>;
  onVoiceError?: (msg: string) => void;
}

export function ProjectBoard({
  serverName,
  view,
  fetchedAtMs,
  nowMs,
  loading,
  keyboardDisabled,
  settings,
  composerInputRef,
  onOpenSidebar,
  onUpdateSettings,
  onCycleTaskFilter,
  onRefresh,
  onCopyResume,
  onOpenDrawer,
  onQuickReply,
  onSendMessage,
  onSetMaster,
  onRenameProject,
  onVoiceError,
}: ProjectBoardProps) {
  const [collapsed, setCollapsed] = useState<Record<string, boolean>>({});
  const taskOrder = settings.defaultTaskOrder;
  const compact = settings.density === "compact";
  const [rightTab, setRightTab] = useState<
    "messages" | "agents" | "decisions" | "recent"
  >(settings.defaultSideTab);
  const [mobilePane, setMobilePane] = useState<"board" | "side">("board");
  const [questionFilter, setQuestionFilter] = useState<
    "active" | "all" | "resolved"
  >("active");
  const [messageScope, setMessageScope] = useState<"general" | "all">("general");
  const [messageTo, setMessageTo] = useState<string | null>(null);
  const [busyMaster, setBusyMaster] = useState<string | null>(null);
  const [confirmMasterHandle, setConfirmMasterHandle] = useState<string | null>(
    null
  );
  const [masterNoteDraft, setMasterNoteDraft] = useState("");
  const [editingName, setEditingName] = useState(false);
  const [nameDraft, setNameDraft] = useState(view.name);
  const [renaming, setRenaming] = useState(false);
  const nameInputRef = useRef<HTMLInputElement | null>(null);
  const [draft, setDraft] = useState("");
  const [sending, setSending] = useState(false);
  const viewIdRef = useRef(view.id);
  viewIdRef.current = view.id;
  const pendingKeyRef = useRef<{ sig: string; key: string } | null>(null);
  const [listening, setListening] = useState(false);
  const [busyQ, setBusyQ] = useState<string | null>(null);
  const [resumeMenuOpen, setResumeMenuOpen] = useState(false);
  const [focusedTaskId, setFocusedTaskId] = useState<string | null>(null);
  const [messagesScrollSignal, setMessagesScrollSignal] = useState(0);
  const sideScrollRef = useRef<HTMLDivElement | null>(null);
  const stickToMessagesBottomRef = useRef(true);
  const programmaticScrollUntilRef = useRef(0);
  const prevMessagesCtxRef = useRef<string>("");
  const prevMessagesSigRef = useRef<string>("");
  const prevMessagesSignalRef = useRef(0);
  const messagesEndRef = useRef<HTMLDivElement | null>(null);
  const resumeMenuRef = useRef<HTMLDivElement | null>(null);
  const taskRowRefs = useRef<Map<string, HTMLDivElement>>(new Map());

  useEffect(() => {
    setRightTab(settings.defaultSideTab);
  }, [settings.defaultSideTab]);

  useEffect(() => {
    setEditingName(false);
    setNameDraft(view.name);
    setQuestionFilter("active");
    setMessageTo(null);
    setConfirmMasterHandle(null);
    setMasterNoteDraft("");
    pendingKeyRef.current = null;
  }, [view.id]);

  useEffect(() => {
    syncTextareaHeight(composerInputRef.current);
  }, [draft, view.id, mobilePane, settings.fontScale, composerInputRef]);

  useEffect(() => {
    if (editingName) {
      nameInputRef.current?.focus();
      nameInputRef.current?.select();
    }
  }, [editingName]);

  const startRename = () => {
    setNameDraft(view.name);
    setEditingName(true);
  };

  const commitRename = async () => {
    const trimmed = nameDraft.trim();
    if (!trimmed || renaming) return;
    if (trimmed === view.name) {
      setEditingName(false);
      return;
    }
    setRenaming(true);
    try {
      await onRenameProject(trimmed);
      setEditingName(false);
    } finally {
      setRenaming(false);
    }
  };

  const changeTaskOrder = (
    next: "priority" | "newest" | "active" | "oldest"
  ) => {
    onUpdateSettings({ defaultTaskOrder: next });
  };

  const toggleDensity = () => {
    onUpdateSettings({ density: compact ? "comfy" : "compact" });
  };

  const pres = presenceMeta(view.presence);
  const pct =
    view.counts.total > 0
      ? Math.round((view.counts.done / view.counts.total) * 100)
      : 0;
  const sessions = view.sessions ?? [];
  const agents = useMemo(() => view.agents ?? [], [view.agents]);
  const locks = useMemo(() => view.locks ?? [], [view.locks]);
  const activeAgents = useMemo(
    () => agents.filter((a) => a.active),
    [agents]
  );
  const sortedAgents = useMemo(() => {
    const masterNorm = view.master ? normalizeHandle(view.master) : null;
    return [...agents].sort((a, b) => {
      const aMaster = a.is_master || (masterNorm !== null && a.handle === masterNorm) ? 0 : 1;
      const bMaster = b.is_master || (masterNorm !== null && b.handle === masterNorm) ? 0 : 1;
      if (aMaster !== bMaster) return aMaster - bMaster;
      const aAct = a.active ? 0 : 1;
      const bAct = b.active ? 0 : 1;
      if (aAct !== bAct) return aAct - bAct;
      if (a.active) return a.handle.localeCompare(b.handle);
      return b.last_seen.localeCompare(a.last_seen);
    });
  }, [agents, view.master]);

  const effectiveRecipient = useMemo(
    () => resolveRecipientAgent(agents, view.master, messageTo),
    [agents, view.master, messageTo]
  );

  const sortedQuestions = useMemo(
    () => sortQuestions(view.questions),
    [view.questions]
  );

  const resolvedQuestions = useMemo(
    () => view.resolved_questions ?? [],
    [view.resolved_questions]
  );

  const displayedQuestions = useMemo(() => {
    if (questionFilter === "active") return sortedQuestions;
    if (questionFilter === "resolved") return resolvedQuestions;
    return [...sortedQuestions, ...resolvedQuestions];
  }, [questionFilter, sortedQuestions, resolvedQuestions]);

  const threadCounts = useMemo(
    () => countThreadTurns(view.messages),
    [view.messages]
  );

  const humanMessages = useMemo(
    () => view.messages.filter((m) => !m.by),
    [view.messages]
  );

  const agentMessages = useMemo(
    () => view.messages.filter((m) => Boolean(m.by)),
    [view.messages]
  );

  // Hide the Agents tab and redundant solo-recipient chips when there's only 0 or 1 active push agent
  // and no locks or peer agent messages.
  const isSoloPushMode =
    agents.length <= 1 &&
    activeAgents.length <= 1 &&
    (activeAgents[0]?.mode ?? "push") === "push" &&
    locks.length === 0 &&
    agentMessages.length === 0;
  const showAgentsTab = !isSoloPushMode;

  useEffect(() => {
    if (!showAgentsTab && rightTab === "agents") {
      setRightTab("messages");
    }
  }, [showAgentsTab, rightTab]);

  const generalMessages = useMemo(
    () => humanMessages.filter((m) => messageTarget(m) === null),
    [humanMessages]
  );

  const threadedMessageCount = humanMessages.length - generalMessages.length;

  const visibleMessages =
    messageScope === "all" ? humanMessages : generalMessages;

  const messagesSignature = useMemo(() => {
    const last = visibleMessages[visibleMessages.length - 1];
    const lastReply = last?.replies[last.replies.length - 1];
    const replyTotal = visibleMessages.reduce(
      (acc, m) => acc + m.replies.length,
      0
    );
    return `${visibleMessages.length}:${replyTotal}:${last?.m ?? ""}:${lastReply?.at ?? last?.at ?? ""}`;
  }, [visibleMessages]);

  // Reset scroll top when switching to a non-Messages side tab or switching projects.
  useEffect(() => {
    if (rightTab !== "messages" && sideScrollRef.current) {
      sideScrollRef.current.scrollTop = 0;
    }
  }, [rightTab, view.id]);

  // Interrupt programmatic Messages auto-scroll on user gesture and keep bottom pinned
  // when the scroll container shrinks (e.g. mobile soft keyboard opening).
  useEffect(() => {
    if (rightTab !== "messages") return;
    const el = sideScrollRef.current;
    if (!el) return;

    const onUserGesture = () => {
      programmaticScrollUntilRef.current = 0;
    };
    el.addEventListener("wheel", onUserGesture, { passive: true });
    el.addEventListener("touchstart", onUserGesture, { passive: true });
    el.addEventListener("pointerdown", onUserGesture, { passive: true });

    let ro: ResizeObserver | null = null;
    if (typeof ResizeObserver !== "undefined") {
      let prevHeight = el.clientHeight;
      ro = new ResizeObserver(() => {
        const nextHeight = el.clientHeight;
        if (nextHeight === prevHeight) return;
        prevHeight = nextHeight;
        if (!stickToMessagesBottomRef.current) return;
        programmaticScrollUntilRef.current = Date.now() + 200;
        el.scrollTo({ top: el.scrollHeight, behavior: "auto" });
      });
      ro.observe(el);
    }

    return () => {
      el.removeEventListener("wheel", onUserGesture);
      el.removeEventListener("touchstart", onUserGesture);
      el.removeEventListener("pointerdown", onUserGesture);
      ro?.disconnect();
    };
  }, [rightTab, mobilePane, view.id]);

  // Auto-scroll the Messages tab to the latest message on open/tab-switch, send, and new replies.
  useEffect(() => {
    if (rightTab !== "messages") {
      prevMessagesCtxRef.current = "";
      return;
    }
    const ctx = `${view.id}:${messageScope}:${mobilePane}`;
    const ctxChanged = prevMessagesCtxRef.current !== ctx;
    const sigChanged = prevMessagesSigRef.current !== messagesSignature;
    const signalChanged = prevMessagesSignalRef.current !== messagesScrollSignal;

    prevMessagesCtxRef.current = ctx;
    prevMessagesSigRef.current = messagesSignature;
    prevMessagesSignalRef.current = messagesScrollSignal;

    if (!ctxChanged && !sigChanged && !signalChanged) return;
    if (!ctxChanged && !signalChanged && !stickToMessagesBottomRef.current) {
      return;
    }

    stickToMessagesBottomRef.current = true;
    const behavior: ScrollBehavior = ctxChanged ? "auto" : "smooth";
    programmaticScrollUntilRef.current = Date.now() + (ctxChanged ? 150 : 700);

    const raf = requestAnimationFrame(() => {
      const el = sideScrollRef.current;
      if (el) {
        el.scrollTo({ top: el.scrollHeight, behavior });
      } else {
        messagesEndRef.current?.scrollIntoView({ behavior, block: "end" });
      }
    });
    return () => cancelAnimationFrame(raf);
  }, [
    view.id,
    rightTab,
    messageScope,
    mobilePane,
    messagesSignature,
    messagesScrollSignal,
  ]);

  const taskFilter = settings.taskFilter;

  const taskTree = useMemo(() => {
    const isPending = (t: TaskView) =>
      t.status !== "done" && t.status !== "cancelled";
    const isActive = (t: TaskView) =>
      t.status === "in_progress" ||
      t.status === "stalled" ||
      t.status === "failed";
    let nodes = buildTaskTree(view.tasks);
    if (taskFilter !== "all") {
      const keep = taskFilter === "active" ? isActive : isPending;
      nodes = nodes
        .map((n) => ({
          task: n.task,
          children: n.children.filter(keep),
        }))
        .filter((n) => keep(n.task) || n.children.length > 0);
    }
    if (taskOrder === "priority") {
      const rank = (t: TaskView) => t.priority ?? 99;
      const effectiveRank = (n: { task: TaskView; children: TaskView[] }) => {
        const openChildRanks = n.children
          .filter(isPending)
          .map(rank);
        return Math.min(rank(n.task), ...openChildRanks);
      };
      const hasOpen = (n: { task: TaskView; children: TaskView[] }) =>
        isPending(n.task) || n.children.some(isPending);
      const rev = [...nodes].reverse().map((n) => ({
        task: n.task,
        children: [...n.children].sort((a, b) => {
          const oa = isPending(a) ? 0 : 1;
          const ob = isPending(b) ? 0 : 1;
          if (oa !== ob) return oa - ob;
          return rank(a) - rank(b);
        }),
      }));
      return rev.sort((a, b) => {
        const oa = hasOpen(a) ? 0 : 1;
        const ob = hasOpen(b) ? 0 : 1;
        if (oa !== ob) return oa - ob;
        return effectiveRank(a) - effectiveRank(b);
      });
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
  }, [view.tasks, taskFilter, taskOrder]);

  // Flat list of currently visible task IDs for j/k/Enter navigation
  const visibleTaskIds = useMemo(() => {
    const ids: string[] = [];
    for (const { task, children } of taskTree) {
      ids.push(task.id);
      if (children.length > 0 && !collapsed[task.id]) {
        for (const c of children) ids.push(c.id);
      }
    }
    return ids;
  }, [taskTree, collapsed]);

  // Reset focus when switching projects
  useEffect(() => {
    setFocusedTaskId(null);
    setResumeMenuOpen(false);
  }, [view.id]);

  // Close resume dropdown on outside click
  useEffect(() => {
    if (!resumeMenuOpen) return;
    const onDown = (e: MouseEvent) => {
      if (
        resumeMenuRef.current &&
        !resumeMenuRef.current.contains(e.target as Node)
      ) {
        setResumeMenuOpen(false);
      }
    };
    window.addEventListener("mousedown", onDown);
    return () => window.removeEventListener("mousedown", onDown);
  }, [resumeMenuOpen]);

  // j / k / ArrowDown / ArrowUp / Enter task list keyboard navigation
  useEffect(() => {
    if (keyboardDisabled) return;
    const onKey = (e: KeyboardEvent) => {
      if (isEditableTarget(e.target)) {
        return;
      }
      if (e.metaKey || e.ctrlKey || e.altKey) return;
      if (visibleTaskIds.length === 0) return;

      if (e.key === "j" || e.key === "ArrowDown") {
        e.preventDefault();
        setFocusedTaskId((cur) => {
          const idx = cur ? visibleTaskIds.indexOf(cur) : -1;
          const next = visibleTaskIds[Math.min(idx + 1, visibleTaskIds.length - 1)];
          taskRowRefs.current.get(next)?.scrollIntoView({ block: "nearest" });
          return next;
        });
      } else if (e.key === "k" || e.key === "ArrowUp") {
        e.preventDefault();
        setFocusedTaskId((cur) => {
          const idx = cur ? visibleTaskIds.indexOf(cur) : visibleTaskIds.length;
          const next = visibleTaskIds[Math.max(idx - 1, 0)];
          taskRowRefs.current.get(next)?.scrollIntoView({ block: "nearest" });
          return next;
        });
      } else if (e.key === "Enter" && focusedTaskId) {
        if (visibleTaskIds.includes(focusedTaskId)) {
          e.preventDefault();
          onOpenDrawer({ kind: "task", id: focusedTaskId });
        }
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [keyboardDisabled, visibleTaskIds, focusedTaskId, onOpenDrawer]);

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

  const handleVoiceMessage = async () => {
    if (listening || sending) return;
    setListening(true);
    try {
      const res = await startVoiceInput(
        `Message for ${view.name}`,
        composerInputRef.current
      );
      if (res.kind === "text") {
        setDraft((prev) =>
          prev.trim() ? `${prev.trim()} ${res.text}` : res.text
        );
        composerInputRef.current?.focus();
      }
    } catch (err) {
      onVoiceError?.(String(err));
    } finally {
      setListening(false);
    }
  };

  const handleSend = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const text = draft.trim();
    if (!text || sending) return;
    const sentProjectId = view.id;
    const toHandle = messageTo ? (effectiveRecipient?.handle ?? messageTo) : null;
    const sig = `${sentProjectId}\0${toHandle ?? ""}\0${text}`;
    if (!pendingKeyRef.current || pendingKeyRef.current.sig !== sig) {
      pendingKeyRef.current = { sig, key: newIdempotencyKey() };
    }
    const idempotencyKey = pendingKeyRef.current.key;
    setSending(true);
    try {
      await onSendMessage(text, null, undefined, toHandle, idempotencyKey);
      pendingKeyRef.current = null;
      if (viewIdRef.current === sentProjectId) {
        setDraft("");
        setRightTab("messages");
        stickToMessagesBottomRef.current = true;
        setMessagesScrollSignal((v) => v + 1);
      }
    } finally {
      setSending(false);
    }
  };

  const handleMakeMaster = async (handle: string, note?: string | null) => {
    if (busyMaster) return;
    setBusyMaster(handle);
    try {
      await onSetMaster(handle, note?.trim() || null);
      setConfirmMasterHandle(null);
      setMasterNoteDraft("");
    } finally {
      setBusyMaster(null);
    }
  };

  const handleMessageAgent = (handle: string) => {
    setMessageTo(handle);
    setMobilePane("side");
    requestAnimationFrame(() => composerInputRef.current?.focus());
  };

  const toggleParent = (id: string) =>
    setCollapsed((prev) => ({ ...prev, [id]: !prev[id] }));

  return (
    <div className="flex h-full min-w-0 flex-1 flex-col bg-zinc-950">
      {/* Compact Project Header */}
      <header className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-zinc-800/80 px-3.5 py-2 pt-[max(0.5rem,env(safe-area-inset-top))]">
        <div className="min-w-0">
          <div className="flex items-center gap-2">
            <button
              onClick={onOpenSidebar}
              aria-label="Open servers menu"
              className="rounded border border-zinc-800 bg-zinc-900 p-1 text-zinc-300 hover:bg-zinc-800 md:hidden"
            >
              <Menu className="h-4 w-4" />
            </button>
            <span className="rounded bg-zinc-800/90 px-1.5 py-0.2 font-mono text-[10px] text-zinc-400">
              {serverName}
            </span>
            {editingName ? (
              <form
                onSubmit={(e) => {
                  e.preventDefault();
                  void commitRename();
                }}
                className="flex items-center gap-1"
              >
                <input
                  ref={nameInputRef}
                  type="text"
                  maxLength={40}
                  disabled={renaming}
                  value={nameDraft}
                  onChange={(e) => setNameDraft(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === "Escape") {
                      e.preventDefault();
                      setEditingName(false);
                      setNameDraft(view.name);
                    }
                  }}
                  aria-label="Project display name"
                  className="w-44 rounded border border-sky-500/60 bg-zinc-950 px-1.5 py-0.5 text-sm font-semibold text-zinc-100 outline-none"
                />
                <button
                  type="submit"
                  disabled={renaming || !nameDraft.trim()}
                  title="Save project name"
                  className="rounded bg-sky-500 p-1 text-zinc-950 hover:bg-sky-400 disabled:opacity-40"
                >
                  <Check className="h-3 w-3" />
                </button>
                <button
                  type="button"
                  disabled={renaming}
                  onClick={() => {
                    setEditingName(false);
                    setNameDraft(view.name);
                  }}
                  title="Cancel rename"
                  className="rounded border border-zinc-700 bg-zinc-900 p-1 text-zinc-400 hover:text-zinc-100"
                >
                  <X className="h-3 w-3" />
                </button>
              </form>
            ) : (
              <div className="group/title flex min-w-0 items-center gap-1">
                <h1 className="truncate text-sm font-semibold tracking-tight text-zinc-100">
                  {view.name}
                </h1>
                <button
                  type="button"
                  onClick={startRename}
                  title="Rename project display name"
                  aria-label="Rename project"
                  className="rounded p-0.5 text-zinc-500 opacity-70 transition hover:bg-zinc-800 hover:text-zinc-100 group-hover/title:opacity-100"
                >
                  <Pencil className="h-3 w-3" />
                </button>
              </div>
            )}
            <span
              className={`inline-flex items-center gap-1 rounded-full border px-1.5 py-0.2 text-[10px] font-medium ${pres.badge}`}
            >
              <span className={`h-1.5 w-1.5 rounded-full ${pres.dot}`} />
              {pres.label}
            </span>
            {agents.length > 0 && (
              <button
                type="button"
                onClick={() => {
                  setRightTab("agents");
                  setMobilePane("side");
                }}
                title="View agents, locks, and peer activity"
                className="inline-flex items-center gap-1 rounded-full border border-zinc-800 bg-zinc-900/90 px-2 py-0.2 text-[10px] font-medium text-zinc-300 transition hover:border-zinc-700 hover:text-white"
              >
                <Users className="h-2.5 w-2.5 text-sky-400" />
                <span>
                  {activeAgents.length > 0
                    ? `${activeAgents.length} agent${activeAgents.length === 1 ? "" : "s"}`
                    : `${agents.length} recent`}
                </span>
                {view.master && (
                  <span
                    className={`font-mono ${agentColorStyle(findAgent(agents, view.master)?.color).text}`}
                  >
                    · @{normalizeHandle(view.master)} ★
                  </span>
                )}
              </button>
            )}
            <span className="font-mono text-[10px] text-zinc-500">
              plan {view.plan.number}
            </span>
          </div>
          {view.about && (
            <p className="mt-0.5 truncate text-[11px] text-zinc-500">
              {view.about}
            </p>
          )}
        </div>

        <div className="flex items-center gap-2">
          {/* Overall progress */}
          <div className="flex items-center gap-2">
            <div className="h-1.5 w-20 overflow-hidden rounded-full bg-zinc-800">
              <div
                className={`h-full rounded-full transition-all ${
                  pct === 100 ? "bg-emerald-400" : "bg-sky-400"
                }`}
                style={{ width: `${pct}%` }}
              />
            </div>
            <span className="font-mono text-[11px] text-zinc-300">
              {view.counts.done}/{view.counts.total}
            </span>
          </div>

          {/* One-click Copy Resume command */}
          {sessions.length > 0 && (
            <div ref={resumeMenuRef} className="relative">
              <button
                onClick={() => {
                  if (sessions.length === 1) {
                    onCopyResume(sessions[0].resume, sessions[0].agent);
                  } else {
                    setResumeMenuOpen((v) => !v);
                  }
                }}
                title={
                  sessions.length === 1
                    ? `Copy resume command: ${sessions[0].resume}`
                    : "Copy an agent resume command"
                }
                className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-900 px-2 py-1 text-[11px] font-medium text-zinc-300 transition hover:border-zinc-700 hover:text-white"
              >
                <Terminal className="h-3 w-3 text-emerald-400" />
                <span>Resume</span>
                {sessions.length > 1 && (
                  <ChevronDown className="h-3 w-3 text-zinc-500" />
                )}
              </button>

              {resumeMenuOpen && sessions.length > 1 && (
                <div className="absolute right-0 z-30 mt-1 w-80 overflow-hidden rounded-lg border border-zinc-800 bg-zinc-900 shadow-2xl">
                  <div className="border-b border-zinc-800/80 px-2.5 py-1.5 text-[10px] font-semibold tracking-wider text-zinc-500 uppercase">
                    Copy session resume command
                  </div>
                  <div className="divide-y divide-zinc-800/60">
                    {sessions.map((s) => (
                      <button
                        key={`${s.agent}:${s.id}`}
                        onClick={() => {
                          onCopyResume(s.resume, s.agent);
                          setResumeMenuOpen(false);
                        }}
                        className="flex w-full items-start justify-between gap-2 px-2.5 py-2 text-left transition hover:bg-zinc-800/70"
                      >
                        <div className="min-w-0 flex-1">
                          <div className="flex items-center gap-1.5 text-[11px]">
                            <span className="font-semibold text-zinc-100">
                              {s.agent}
                            </span>
                            <span className="text-[10px] text-zinc-500">
                              {formatTimestamp(s.at, settings.timeFormat, nowMs)}
                            </span>
                          </div>
                          <p className="mt-0.5 truncate font-mono text-[10px] text-zinc-400">
                            {s.resume}
                          </p>
                        </div>
                        <Copy className="mt-1 h-3 w-3 shrink-0 text-zinc-500" />
                      </button>
                    ))}
                  </div>
                </div>
              )}
            </div>
          )}

          <button
            onClick={toggleDensity}
            title={
              compact
                ? "Switch to comfortable spacing"
                : "Switch to compact TUI density"
            }
            className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-900 px-2 py-1 text-[11px] font-medium text-zinc-400 transition hover:text-zinc-100"
          >
            <Rows3 className="h-3 w-3" />
            <span>{compact ? "Compact" : "Comfy"}</span>
          </button>

          <button
            onClick={onCycleTaskFilter}
            title="Filter tasks: All / Pending / Active (h)"
            className={`inline-flex items-center gap-1 rounded border px-2 py-1 text-[11px] font-medium transition ${
              taskFilter !== "all"
                ? "border-sky-500/40 bg-sky-500/15 text-sky-200"
                : "border-zinc-800 bg-zinc-900 text-zinc-400 hover:text-zinc-100"
            }`}
          >
            {taskFilter !== "all" ? (
              <Eye className="h-3 w-3" />
            ) : (
              <EyeOff className="h-3 w-3" />
            )}
            <span>
              {taskFilter === "active"
                ? "Active"
                : taskFilter === "pending"
                  ? "Pending"
                  : "All"}
            </span>
          </button>

          <button
            onClick={onRefresh}
            title="Refresh view (r)"
            className="rounded border border-zinc-800 bg-zinc-900 p-1 text-zinc-400 transition hover:text-zinc-100"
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
        <div
          className={`${
            mobilePane === "board" ? "flex" : "hidden lg:flex"
          } min-w-0 flex-1 flex-col overflow-y-auto lg:border-r lg:border-zinc-800/80 ${
            compact ? "p-3" : "p-5"
          }`}
        >
          {/* Questions Band (Active by default, toggleable to All / Resolved) */}
          {(sortedQuestions.length > 0 || resolvedQuestions.length > 0) && (
            <section className={compact ? "mb-3.5" : "mb-6"}>
              <div className="mb-1.5 flex flex-wrap items-center justify-between gap-2">
                <div className="flex items-center gap-1.5">
                  <HelpCircle
                    className={`h-3.5 w-3.5 ${
                      sortedQuestions.length > 0
                        ? "text-amber-400"
                        : "text-zinc-500"
                    }`}
                  />
                  <h2
                    className={`text-[11px] font-semibold tracking-wider uppercase ${
                      sortedQuestions.length > 0
                        ? "text-amber-200"
                        : "text-zinc-400"
                    }`}
                  >
                    {questionFilter === "active"
                      ? `Open Questions (${sortedQuestions.length})`
                      : questionFilter === "resolved"
                        ? `Resolved Questions (${resolvedQuestions.length})`
                        : `Questions (${sortedQuestions.length + resolvedQuestions.length})`}
                  </h2>
                </div>
                {resolvedQuestions.length > 0 ? (
                  <div className="flex items-center gap-0.5 rounded-md border border-zinc-800/80 bg-zinc-900/70 p-0.5 text-[10px]">
                    {(
                      [
                        {
                          id: "active",
                          label: `Active (${sortedQuestions.length})`,
                        },
                        {
                          id: "resolved",
                          label: `Resolved (${resolvedQuestions.length})`,
                        },
                        {
                          id: "all",
                          label: `All (${sortedQuestions.length + resolvedQuestions.length})`,
                        },
                      ] as const
                    ).map((opt) => (
                      <button
                        key={opt.id}
                        onClick={() => setQuestionFilter(opt.id)}
                        className={`rounded px-1.5 py-0.5 font-medium transition ${
                          questionFilter === opt.id
                            ? "bg-zinc-800 text-zinc-100"
                            : "text-zinc-500 hover:text-zinc-300"
                        }`}
                      >
                        {opt.label}
                      </button>
                    ))}
                  </div>
                ) : (
                  <span className="text-[10px] text-zinc-500">
                    Click for options, context &amp; thread
                  </span>
                )}
              </div>

              {displayedQuestions.length > 0 && (
                <div className="divide-y divide-amber-500/15 overflow-hidden rounded-lg border border-amber-500/25 bg-amber-500/[0.04]">
                  {displayedQuestions.map((q) => {
                    const st = q.state ?? "open";
                    const isOpen = st === "open";
                    const prio = priorityStyle(q.priority);
                    const sureCls = surenessStyle(q.sure);
                    const isBusy = busyQ === q.q;
                    const qTurns = threadCounts.get(q.q) ?? 0;
                    return (
                      <div
                        key={q.q}
                        onClick={() =>
                          onOpenDrawer({ kind: "question", q: q.q })
                        }
                        className={`group flex cursor-pointer items-center justify-between gap-2.5 transition ${
                          isOpen
                            ? "hover:bg-amber-500/[0.08]"
                            : "bg-zinc-900/60 hover:bg-zinc-800/60"
                        } ${compact ? "px-2.5 py-1.5" : "px-3.5 py-2.5"}`}
                      >
                        <div className="min-w-0 flex-1">
                          <div className="flex flex-wrap items-center gap-1.5">
                            {isOpen ? (
                              <span
                                className={`rounded border px-1 py-0.2 font-mono text-[10px] font-semibold ${prio.cls}`}
                              >
                                {prio.label}
                              </span>
                            ) : (
                              <span
                                className={`inline-flex items-center gap-0.5 rounded border px-1.5 py-0.2 font-mono text-[10px] font-semibold uppercase ${
                                  st === "answered"
                                    ? "border-emerald-500/35 bg-emerald-500/15 text-emerald-300"
                                    : "border-zinc-700 bg-zinc-800 text-zinc-400"
                                }`}
                              >
                                {st === "answered" ? (
                                  <CheckCircle2 className="h-2.5 w-2.5" />
                                ) : (
                                  <XCircle className="h-2.5 w-2.5" />
                                )}
                                {st}
                              </span>
                            )}
                            <span
                              className={`font-mono text-[11px] font-semibold ${
                                isOpen ? "text-amber-200" : "text-zinc-300"
                              }`}
                            >
                              {q.q}
                            </span>
                            {q.task && (
                              <span className="rounded bg-zinc-800/90 px-1 py-0.2 font-mono text-[10px] text-zinc-400">
                                {q.task}
                              </span>
                            )}
                            <span
                              className={`min-w-0 truncate text-xs font-medium ${
                                isOpen ? "text-zinc-100" : "text-zinc-300"
                              }`}
                            >
                              {q.text}
                            </span>
                            {q.why && (
                              <span
                                title="Has detailed context — click to read"
                                className="inline-flex shrink-0 items-center text-zinc-500"
                              >
                                <FileText className="h-3 w-3" />
                              </span>
                            )}
                            {qTurns > 0 && (
                              <span
                                title={`${qTurns} message${qTurns === 1 ? "" : "s"} in thread`}
                                className="inline-flex shrink-0 items-center gap-0.5 rounded bg-sky-500/15 px-1.5 py-0.2 font-mono text-[10px] text-sky-300"
                              >
                                <MessageSquare className="h-2.5 w-2.5" />
                                {qTurns}
                              </span>
                            )}
                            {isOpen && q.recall_pending && (
                              <span className="rounded bg-sky-500/20 px-1.5 py-0.2 text-[10px] font-medium text-sky-300">
                                {q.reply
                                  ? `sent (${q.reply.how})`
                                  : "recalled"}
                              </span>
                            )}
                          </div>
                          {isOpen && q.pick && (() => {
                            const delta = pickDeltaMeta(q);
                            return (
                              <div className="mt-0.5 flex flex-wrap items-center gap-1.5 text-[11px]">
                                <span className="text-zinc-500">pick:</span>
                                <span className="truncate text-zinc-300">
                                  {q.pick}
                                </span>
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
                                <span className="text-[10px] text-zinc-600">
                                  ·{" "}
                                  {formatTimestamp(
                                    q.asked,
                                    settings.timeFormat,
                                    nowMs
                                  )}
                                </span>
                              </div>
                            );
                          })()}
                          {!isOpen && q.resolution && (
                            <div className="mt-0.5 flex flex-wrap items-center gap-1.5 text-[11px]">
                              <span className="text-zinc-500">
                                {st === "answered" ? "answer:" : "reason:"}
                              </span>
                              <span className="truncate text-zinc-300">
                                {q.resolution}
                              </span>
                              {q.resolved_at && (
                                <span className="text-[10px] text-zinc-600">
                                  ·{" "}
                                  {formatTimestamp(
                                    q.resolved_at,
                                    settings.timeFormat,
                                    nowMs
                                  )}
                                </span>
                              )}
                            </div>
                          )}
                        </div>

                        {isOpen && (
                          <div
                            className="flex shrink-0 items-center gap-1"
                            onClick={(e) => e.stopPropagation()}
                          >
                            {q.pick && (
                              <button
                                disabled={isBusy}
                                onClick={() => handleQuickReply(q.q, "accept")}
                                className="inline-flex items-center gap-1 rounded bg-emerald-500/15 px-2 py-1 text-[11px] font-medium text-emerald-300 ring-1 ring-emerald-500/30 transition hover:bg-emerald-500/25 disabled:opacity-50"
                              >
                                <Check className="h-3 w-3" />
                                <span>Accept</span>
                              </button>
                            )}
                            <button
                              disabled={isBusy}
                              onClick={() => handleQuickReply(q.q, "ask")}
                              className="rounded bg-zinc-800/90 px-2 py-1 text-[11px] font-medium text-zinc-300 ring-1 ring-zinc-700/80 transition hover:bg-zinc-700 hover:text-white disabled:opacity-50"
                            >
                              Ask
                            </button>
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}
            </section>
          )}

          {/* Tasks Tree */}
          <section>
            <div className="mb-1.5 flex items-center justify-between gap-2">
              <h2 className="text-[11px] font-semibold tracking-wider text-zinc-400 uppercase">
                Tasks ({view.tasks.length})
              </h2>
              <div className="flex items-center gap-0.5 rounded border border-zinc-800 bg-zinc-900/90 p-0.5 text-[10px]">
                {(
                  [
                    { id: "priority", label: "Priority" },
                    { id: "newest", label: "Newest" },
                    { id: "active", label: "Active" },
                    { id: "oldest", label: "Oldest" },
                  ] as const
                ).map((opt) => (
                  <button
                    key={opt.id}
                    onClick={() => changeTaskOrder(opt.id)}
                    className={`rounded px-1.5 py-0.5 font-medium transition ${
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
              <div className="rounded-lg border border-dashed border-zinc-800 p-6 text-center text-xs text-zinc-500">
                {taskFilter === "active"
                  ? "No active tasks (in progress, stalled, or failed). Press h to show all."
                  : taskFilter === "pending"
                    ? "All tasks are completed or cancelled. Press h to show all."
                    : "No tasks logged in the current plan yet."}
              </div>
            ) : (
              <div className="divide-y divide-zinc-800/50 overflow-hidden rounded-lg border border-zinc-800/80 bg-zinc-900/35">
                {taskTree.map(({ task, children }) => {
                  const isCollapsed = !!collapsed[task.id];
                  return (
                    <div key={task.id}>
                      <TaskRow
                        refCb={(el) => {
                          if (el) taskRowRefs.current.set(task.id, el);
                          else taskRowRefs.current.delete(task.id);
                        }}
                        task={task}
                        agents={agents}
                        master={view.master}
                        locks={locks}
                        threadCount={threadCounts.get(task.id) ?? 0}
                        fetchedAtMs={fetchedAtMs}
                        nowMs={nowMs}
                        compact={compact}
                        settings={settings}
                        focused={focusedTaskId === task.id}
                        hasChildren={children.length > 0}
                        collapsed={isCollapsed}
                        onToggle={() => toggleParent(task.id)}
                        onClick={() => {
                          setFocusedTaskId(task.id);
                          onOpenDrawer({ kind: "task", id: task.id });
                        }}
                      />
                      {children.length > 0 && !isCollapsed && (
                        <div className="divide-y divide-zinc-800/30 border-t border-zinc-800/40 bg-zinc-950/35">
                          {children.map((child) => (
                            <TaskRow
                              key={child.id}
                              refCb={(el) => {
                                if (el) taskRowRefs.current.set(child.id, el);
                                else taskRowRefs.current.delete(child.id);
                              }}
                              task={child}
                              agents={agents}
                              master={view.master}
                              locks={locks}
                              threadCount={threadCounts.get(child.id) ?? 0}
                              fetchedAtMs={fetchedAtMs}
                              nowMs={nowMs}
                              compact={compact}
                              settings={settings}
                              focused={focusedTaskId === child.id}
                              isChild
                              hasChildren={false}
                              collapsed={false}
                              onToggle={() => {}}
                              onClick={() => {
                                setFocusedTaskId(child.id);
                                onOpenDrawer({ kind: "task", id: child.id });
                              }}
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

        {/* Right column: Messages / Agents / Decisions / Recent + inline composer */}
        <div
          className={`${
            mobilePane === "side" ? "flex w-full" : "hidden lg:flex"
          } shrink-0 flex-col bg-zinc-950/60 lg:w-[390px] xl:w-[410px]`}
        >
          {/* Tabs (desktop only; < lg uses the bottom nav bar) */}
          <div className="hidden shrink-0 overflow-x-auto border-b border-zinc-800/80 px-1.5 pt-1.5 lg:flex">
            {(
              [
                {
                  id: "messages",
                  label: "Messages",
                  count: generalMessages.length,
                  icon: MessageSquare,
                },
                {
                  id: "agents",
                  label: "Agents",
                  count:
                    activeAgents.length > 0
                      ? activeAgents.length
                      : agents.length > 0
                        ? agents.length
                        : agentMessages.length,
                  icon: Users,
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
            )
              .filter((tab) => tab.id !== "agents" || showAgentsTab)
              .map((tab) => {
              const Icon = tab.icon;
              const active = rightTab === tab.id;
              return (
                <button
                  key={tab.id}
                  onClick={() => setRightTab(tab.id)}
                  className={`flex flex-1 shrink-0 items-center justify-center gap-1 whitespace-nowrap border-b-2 px-1.5 pb-1.5 text-[11px] font-medium transition ${
                    active
                      ? "border-sky-400 text-zinc-100"
                      : "border-transparent text-zinc-500 hover:text-zinc-300"
                  }`}
                >
                  <Icon className="h-3 w-3 shrink-0" />
                  <span>{tab.label}</span>
                  {tab.count > 0 && (
                    <span
                      className={`rounded px-1 py-0.2 font-mono text-[10px] ${
                        tab.id === "agents" && activeAgents.length > 0
                          ? "bg-emerald-500/15 text-emerald-300"
                          : "bg-zinc-800 text-zinc-400"
                      }`}
                    >
                      {tab.count}
                    </span>
                  )}
                </button>
              );
            })}
          </div>

          {/* Tab content */}
          <div
            ref={sideScrollRef}
            onScroll={() => {
              if (rightTab !== "messages") return;
              if (Date.now() < programmaticScrollUntilRef.current) return;
              const el = sideScrollRef.current;
              if (!el) return;
              const distFromBottom =
                el.scrollHeight - el.scrollTop - el.clientHeight;
              stickToMessagesBottomRef.current = distFromBottom <= 100;
            }}
            className="flex-1 overflow-y-auto p-2.5"
          >
            {rightTab === "messages" && (
              <div className="space-y-2">
                {threadedMessageCount > 0 && (
                  <div className="flex items-center justify-between gap-2 text-[10px]">
                    <span className="text-zinc-500">Scope</span>
                    <div className="flex items-center gap-0.5 rounded-md border border-zinc-800/80 bg-zinc-900/70 p-0.5">
                      <button
                        onClick={() => setMessageScope("general")}
                        className={`rounded px-1.5 py-0.5 font-medium transition ${
                          messageScope === "general"
                            ? "bg-zinc-800 text-zinc-100"
                            : "text-zinc-500 hover:text-zinc-300"
                        }`}
                      >
                        General ({generalMessages.length})
                      </button>
                      <button
                        onClick={() => setMessageScope("all")}
                        className={`rounded px-1.5 py-0.5 font-medium transition ${
                          messageScope === "all"
                            ? "bg-zinc-800 text-zinc-100"
                            : "text-zinc-500 hover:text-zinc-300"
                        }`}
                      >
                        All ({humanMessages.length})
                      </button>
                    </div>
                  </div>
                )}
                {visibleMessages.length === 0 ? (
                  <div className="rounded-lg border border-dashed border-zinc-800 p-4 text-center text-[11px] text-zinc-500">
                    {threadedMessageCount > 0
                      ? `No general messages (${threadedMessageCount} in entity threads).`
                      : "No messages yet. Send a focus note, question, or idea below."}
                  </div>
                ) : (
                  visibleMessages.map((m) => {
                    const target = messageTarget(m);
                    return (
                      <div
                        key={m.m}
                        className="rounded-lg border border-zinc-800/80 bg-zinc-900/60 p-2"
                      >
                        <div className="flex items-center justify-between gap-1.5 text-[10px]">
                          <div className="flex flex-wrap items-center gap-1.5">
                            <span className="font-mono font-semibold text-sky-300">
                              {m.m}
                            </span>
                            {m.to &&
                              !(
                                isSoloPushMode &&
                                normalizeHandle(m.to) === activeAgents[0]?.handle
                              ) && (
                                <AgentBadge
                                  handle={m.to}
                                  agents={agents}
                                  master={view.master}
                                  prefix="→"
                                />
                              )}
                            {target && (
                              <button
                                onClick={() =>
                                  onOpenDrawer(drawerForTarget(target))
                                }
                                title={`Open ${targetLabel(target)} thread`}
                                className="rounded bg-sky-500/15 px-1.5 py-0.2 font-mono text-sky-300 hover:bg-sky-500/25"
                              >
                                {targetLabel(target)}
                              </button>
                            )}
                            {m.from && (
                              <span className="rounded bg-zinc-800 px-1 py-0.2 text-zinc-400">
                                {m.from}
                              </span>
                            )}
                            <span
                              title={
                                m.delivered_by
                                  ? `Delivered by @${normalizeHandle(m.delivered_by)}`
                                  : undefined
                              }
                              className={`rounded px-1 py-0.2 ${
                                m.delivered
                                  ? "bg-emerald-500/10 text-emerald-300"
                                  : "bg-amber-500/15 text-amber-300"
                              }`}
                            >
                              {m.delivered
                                ? "delivered"
                                : undeliveredStatusLabel(
                                    m.to,
                                    agents,
                                    view.master
                                  )}
                            </span>
                          </div>
                          <span className="text-zinc-500">
                            {formatClock(m.at)}
                          </span>
                        </div>
                        <p className="mt-1 whitespace-pre-wrap text-[11px] leading-snug text-zinc-100">
                          {messageBody(m)}
                        </p>
                        {m.replies.length > 0 && (
                          <div className="mt-1.5 space-y-1.5 border-t border-zinc-800/80 pt-1.5">
                            {m.replies.map((r, i) => (
                              <div
                                key={i}
                                className="rounded bg-zinc-950/80 px-2 py-1.5 text-[11px] text-zinc-300 ring-1 ring-zinc-800/70"
                              >
                                <div className="mb-0.5 flex items-center justify-between gap-1.5 text-[10px] text-zinc-500">
                                  <AgentBadge
                                    handle={r.by}
                                    agents={agents}
                                    master={view.master}
                                    fallback="Agent"
                                  />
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
                    );
                  })
                )}
                <div ref={messagesEndRef} />
              </div>
            )}

            {rightTab === "agents" && (
              <div className="space-y-3">
                {/* Master note if set */}
                {view.master_note && (
                  <div className="rounded-lg border border-amber-500/25 bg-amber-500/[0.06] p-2.5 text-[11px]">
                    <div className="mb-1 flex items-center justify-between gap-1.5 text-[10px]">
                      <span className="inline-flex items-center gap-1 font-semibold text-amber-200">
                        <Crown className="h-3 w-3 text-amber-400" />
                        Master note
                      </span>
                      <span className="text-zinc-500">
                        {formatTimestamp(
                          view.master_note.at,
                          settings.timeFormat,
                          nowMs
                        )}
                      </span>
                    </div>
                    <p className="whitespace-pre-wrap leading-snug text-zinc-200">
                      {view.master_note.text}
                    </p>
                  </div>
                )}

                {/* Agent Roster */}
                <div>
                  <div className="mb-1.5 flex items-center justify-between text-[10px] font-semibold tracking-wider text-zinc-500 uppercase">
                    <span className="inline-flex items-center gap-1">
                      <Users className="h-3 w-3 text-sky-400" />
                      Roster ({activeAgents.length} active
                      {agents.length > activeAgents.length
                        ? ` · ${agents.length} total`
                        : ""}
                      )
                    </span>
                  </div>

                  {sortedAgents.length === 0 ? (
                    <div className="rounded-lg border border-dashed border-zinc-800 p-4 text-center text-[11px] text-zinc-500">
                      No agents registered in this project yet.
                    </div>
                  ) : (
                    <div className="space-y-2">
                      {sortedAgents.map((agent) => {
                        const isMaster = Boolean(
                          agent.is_master ||
                            (view.master &&
                              normalizeHandle(view.master) === agent.handle)
                        );
                        const claimedTasks = view.tasks.filter(
                          (t) =>
                            t.owner &&
                            normalizeHandle(t.owner) === agent.handle &&
                            t.status !== "done" &&
                            t.status !== "cancelled"
                        );
                        const heldLocks = locks.filter(
                          (l) => normalizeHandle(l.owner) === agent.handle
                        );
                        const isTargetSelected =
                          effectiveRecipient?.handle === agent.handle;
                        const color = agentColorStyle(agent.color);
                        return (
                          <div
                            key={agent.handle}
                            className={`rounded-lg border p-2.5 transition ${
                              agent.active
                                ? `bg-zinc-900/75 ${isMaster ? "border-amber-500/35" : color.border}`
                                : "border-zinc-800/70 bg-zinc-900/35 opacity-75"
                            }`}
                          >
                            <div className="flex items-center justify-between gap-1.5">
                              <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                                <span
                                  title={agent.active ? "Active" : "Offline"}
                                  className={`h-2 w-2 shrink-0 rounded-full ${
                                    agent.active
                                      ? "bg-emerald-400 shadow-[0_0_6px_rgba(52,211,153,0.65)]"
                                      : "bg-zinc-600"
                                  }`}
                                />
                                <AgentBadge
                                  handle={agent.handle}
                                  agents={agents}
                                  master={view.master}
                                />
                                <span className="rounded bg-zinc-800/90 px-1.5 py-0.2 text-[10px] text-zinc-400">
                                  {agent.tool}
                                </span>
                                <span
                                  title={
                                    agent.mode === "pull"
                                      ? "Pull mode — delivers inbox on next tool/stop/prompt hook"
                                      : "Push mode — live estado wait listener"
                                  }
                                  className={`rounded border px-1 py-0.2 font-mono text-[9px] font-medium ${
                                    agent.mode === "pull"
                                      ? "border-amber-500/30 bg-amber-500/10 text-amber-300"
                                      : "border-sky-500/25 bg-sky-500/10 text-sky-300"
                                  }`}
                                >
                                  {agent.mode}
                                </span>
                                {agent.active && agent.listening && (
                                  <span
                                    title="Live estado wait listener running"
                                    className="rounded border border-emerald-500/30 bg-emerald-500/10 px-1 py-0.2 font-mono text-[9px] font-medium text-emerald-300"
                                  >
                                    listening
                                  </span>
                                )}
                              </div>
                              <span className="shrink-0 text-[10px] text-zinc-500">
                                {formatTimestamp(
                                  agent.last_seen,
                                  settings.timeFormat,
                                  nowMs
                                )}
                              </span>
                            </div>

                            {(agent.pending_inbox > 0 ||
                              claimedTasks.length > 0 ||
                              heldLocks.length > 0) && (
                              <div className="mt-2 flex flex-wrap items-center gap-1.5 text-[10px]">
                                {agent.pending_inbox > 0 && (
                                  <span className="inline-flex items-center gap-1 rounded border border-amber-500/30 bg-amber-500/15 px-1.5 py-0.2 font-mono font-medium text-amber-200">
                                    <Inbox className="h-2.5 w-2.5" />
                                    {agent.pending_inbox} pending
                                  </span>
                                )}
                                {claimedTasks.map((t) => (
                                  <button
                                    key={t.id}
                                    type="button"
                                    onClick={() =>
                                      onOpenDrawer({ kind: "task", id: t.id })
                                    }
                                    title={`${t.id}: ${t.title}`}
                                    className="inline-flex items-center gap-1 rounded border border-zinc-700/80 bg-zinc-800/80 px-1.5 py-0.2 font-mono text-zinc-200 transition hover:border-sky-500/50 hover:text-sky-200"
                                  >
                                    <span>task {t.id}</span>
                                  </button>
                                ))}
                                {heldLocks.map((l) => (
                                  <span
                                    key={l.resource}
                                    title={l.reason ?? `Lock: ${l.resource}`}
                                    className="inline-flex items-center gap-1 rounded border border-amber-500/25 bg-amber-500/10 px-1.5 py-0.2 font-mono text-amber-300"
                                  >
                                    <Lock className="h-2.5 w-2.5" />
                                    {l.resource}
                                  </span>
                                ))}
                              </div>
                            )}

                            {agent.folder && (
                              <p
                                title={agent.folder}
                                className="mt-1.5 truncate font-mono text-[10px] text-zinc-500"
                              >
                                {agent.folder}
                              </p>
                            )}

                            <div className="mt-2 flex items-center gap-1.5">
                              <button
                                type="button"
                                onClick={() => handleMessageAgent(agent.handle)}
                                className={`inline-flex items-center gap-1 rounded border px-2 py-0.5 text-[10px] font-medium transition ${
                                  isTargetSelected
                                    ? "border-sky-500/45 bg-sky-500/15 text-sky-200"
                                    : "border-zinc-700/80 bg-zinc-800/90 text-zinc-300 hover:border-zinc-600 hover:text-white"
                                }`}
                              >
                                <MessageSquare className="h-2.5 w-2.5" />
                                <span>
                                  {isTargetSelected ? "Messaging" : "Message"}
                                </span>
                              </button>
                              {agent.active && !isMaster && (
                                <button
                                  type="button"
                                  disabled={busyMaster !== null}
                                  onClick={() => {
                                    if (confirmMasterHandle === agent.handle) {
                                      setConfirmMasterHandle(null);
                                      setMasterNoteDraft("");
                                    } else {
                                      setConfirmMasterHandle(agent.handle);
                                      setMasterNoteDraft("");
                                    }
                                  }}
                                  className="inline-flex items-center gap-1 rounded border border-amber-500/35 bg-amber-500/10 px-2 py-0.5 text-[10px] font-medium text-amber-200 transition hover:bg-amber-500/20 disabled:opacity-50"
                                >
                                  <Crown className="h-2.5 w-2.5" />
                                  <span>
                                    {busyMaster === agent.handle
                                      ? "Promoting…"
                                      : "Make Master"}
                                  </span>
                                </button>
                              )}
                            </div>
                            {confirmMasterHandle === agent.handle && (
                              <form
                                onSubmit={(e) => {
                                  e.preventDefault();
                                  void handleMakeMaster(
                                    agent.handle,
                                    masterNoteDraft
                                  );
                                }}
                                className="mt-2 space-y-1.5 rounded-md border border-amber-500/30 bg-amber-500/[0.06] p-2"
                              >
                                <div className="text-[10px] font-medium text-amber-200">
                                  Transfer project master to @{agent.handle}?
                                </div>
                                <input
                                  type="text"
                                  value={masterNoteDraft}
                                  onChange={(e) =>
                                    setMasterNoteDraft(e.target.value)
                                  }
                                  disabled={busyMaster !== null}
                                  placeholder="Optional handoff note (e.g. quota, backend lead)…"
                                  className="w-full rounded border border-zinc-700 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-100 placeholder-zinc-500 outline-none focus:border-amber-500/60"
                                />
                                <div className="flex items-center justify-end gap-1.5">
                                  <button
                                    type="button"
                                    disabled={busyMaster !== null}
                                    onClick={() => {
                                      setConfirmMasterHandle(null);
                                      setMasterNoteDraft("");
                                    }}
                                    className="rounded border border-zinc-700 bg-zinc-800 px-2 py-0.5 text-[10px] text-zinc-300 hover:text-white disabled:opacity-50"
                                  >
                                    Cancel
                                  </button>
                                  <button
                                    type="submit"
                                    disabled={busyMaster !== null}
                                    className="rounded bg-amber-500 px-2 py-0.5 text-[10px] font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
                                  >
                                    {busyMaster === agent.handle
                                      ? "Transferring…"
                                      : "Confirm"}
                                  </button>
                                </div>
                              </form>
                            )}
                          </div>
                        );
                      })}
                    </div>
                  )}
                </div>

                {/* Active Locks */}
                {locks.length > 0 && (
                  <div>
                    <div className="mb-1.5 flex items-center gap-1 text-[10px] font-semibold tracking-wider text-zinc-500 uppercase">
                      <Lock className="h-3 w-3 text-amber-400" />
                      <span>Active Locks ({locks.length})</span>
                    </div>
                    <div className="divide-y divide-zinc-800/60 overflow-hidden rounded-lg border border-zinc-800/80 bg-zinc-900/50">
                      {locks.map((l) => (
                        <div key={l.resource} className="p-2 text-[11px]">
                          <div className="flex items-center justify-between gap-1.5">
                            <div className="flex min-w-0 flex-wrap items-center gap-1.5">
                              <span className="truncate font-mono font-semibold text-amber-200">
                                {l.resource}
                              </span>
                              <AgentBadge
                                handle={l.owner}
                                agents={agents}
                                master={view.master}
                              />
                            </div>
                            <span className="shrink-0 text-[10px] text-zinc-500">
                              {formatTimestamp(l.at, settings.timeFormat, nowMs)}
                            </span>
                          </div>
                          {l.reason && (
                            <p className="mt-0.5 text-[10px] leading-snug text-zinc-400">
                              {l.reason}
                            </p>
                          )}
                        </div>
                      ))}
                    </div>
                  </div>
                )}

                {/* Agent Activity / Peer Messages */}
                <div>
                  <div className="mb-1.5 flex items-center gap-1 text-[10px] font-semibold tracking-wider text-zinc-500 uppercase">
                    <Radio className="h-3 w-3 text-violet-400" />
                    <span>Peer Messages ({agentMessages.length})</span>
                  </div>
                  {agentMessages.length === 0 ? (
                    <div className="rounded-lg border border-dashed border-zinc-800 p-3 text-center text-[11px] text-zinc-500">
                      No agent-to-agent messages, handoffs, or takeover notices
                      yet.
                    </div>
                  ) : (
                    <div className="space-y-2">
                      {[...agentMessages].reverse().map((m) => {
                        const target = messageTarget(m);
                        return (
                          <div
                            key={m.m}
                            className="rounded-lg border border-zinc-800/80 bg-zinc-900/60 p-2"
                          >
                            <div className="flex items-center justify-between gap-1.5 text-[10px]">
                              <div className="flex flex-wrap items-center gap-1">
                                <span className="font-mono text-zinc-500">
                                  {m.m}
                                </span>
                                <AgentBadge
                                  handle={m.by}
                                  agents={agents}
                                  master={view.master}
                                />
                                {m.to && (
                                  <AgentBadge
                                    handle={m.to}
                                    agents={agents}
                                    master={view.master}
                                    prefix="→"
                                  />
                                )}
                                {target && (
                                  <button
                                    onClick={() =>
                                      onOpenDrawer(drawerForTarget(target))
                                    }
                                    title={`Open ${targetLabel(target)} thread`}
                                    className="rounded bg-sky-500/15 px-1.5 py-0.2 font-mono text-sky-300 hover:bg-sky-500/25"
                                  >
                                    {targetLabel(target)}
                                  </button>
                                )}
                                <span
                                  title={
                                    m.delivered_by
                                      ? `Delivered by @${normalizeHandle(m.delivered_by)}`
                                      : undefined
                                  }
                                  className={`rounded px-1 py-0.2 ${
                                    m.delivered
                                      ? "bg-emerald-500/10 text-emerald-300"
                                      : "bg-amber-500/15 text-amber-300"
                                  }`}
                                >
                                  {m.delivered ? "delivered" : "waiting"}
                                </span>
                              </div>
                              <span className="shrink-0 text-zinc-500">
                                {formatClock(m.at)}
                              </span>
                            </div>
                            <p className="mt-1 whitespace-pre-wrap text-[11px] leading-snug text-zinc-200">
                              {messageBody(m)}
                            </p>
                            {m.replies.length > 0 && (
                              <div className="mt-1.5 space-y-1.5 border-t border-zinc-800/80 pt-1.5">
                                {m.replies.map((r, i) => (
                                  <div
                                    key={i}
                                    className="rounded bg-zinc-950/80 px-2 py-1.5 text-[11px] text-zinc-300 ring-1 ring-zinc-800/70"
                                  >
                                    <div className="mb-0.5 flex items-center justify-between gap-1.5 text-[10px] text-zinc-500">
                                      <AgentBadge
                                        handle={r.by}
                                        agents={agents}
                                        master={view.master}
                                        fallback="Agent"
                                      />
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
                        );
                      })}
                    </div>
                  )}
                </div>
              </div>
            )}

            {rightTab === "decisions" && (
              <div className="divide-y divide-zinc-800/50 overflow-hidden rounded-lg border border-zinc-800/80 bg-zinc-900/40">
                {view.decisions.length === 0 ? (
                  <div className="p-4 text-center text-[11px] text-zinc-500">
                    No decisions recorded in this plan yet.
                  </div>
                ) : (
                  [...view.decisions].reverse().map((d) => (
                    <button
                      key={d.d}
                      onClick={() => onOpenDrawer({ kind: "decision", d: d.d })}
                      className="w-full px-2.5 py-2 text-left transition hover:bg-zinc-900"
                    >
                      <div className="flex items-center justify-between gap-1.5 text-[10px]">
                        <div className="flex items-center gap-1.5">
                          <span className="font-mono font-semibold text-violet-300">
                            {d.d}
                          </span>
                          {d.task && (
                            <span className="rounded bg-zinc-800 px-1 py-0.2 font-mono text-zinc-400">
                              {d.task}
                            </span>
                          )}
                          {d.alts.length > 0 && (
                            <span className="text-zinc-500">
                              {d.alts.length} alt
                              {d.alts.length === 1 ? "" : "s"}
                            </span>
                          )}
                          {d.body && (
                            <span
                              title="Has full context & reasoning — click to read"
                              className="inline-flex items-center text-zinc-500"
                            >
                              <FileText className="h-2.5 w-2.5" />
                            </span>
                          )}
                          {(threadCounts.get(d.d) ?? 0) > 0 && (
                            <span
                              title={`${threadCounts.get(d.d)} in thread`}
                              className="inline-flex items-center gap-0.5 rounded bg-sky-500/15 px-1 py-0.2 font-mono text-sky-300"
                            >
                              <MessageSquare className="h-2.5 w-2.5" />
                              {threadCounts.get(d.d)}
                            </span>
                          )}
                        </div>
                        <span className="text-zinc-500">
                          {formatTimestamp(d.at, settings.timeFormat, nowMs)}
                        </span>
                      </div>
                      <p className="mt-0.5 line-clamp-2 text-[11px] leading-snug text-zinc-200">
                        {d.text}
                      </p>
                    </button>
                  ))
                )}
              </div>
            )}

            {rightTab === "recent" && (
              <div className="divide-y divide-zinc-800/40 overflow-hidden rounded-lg border border-zinc-800/70 bg-zinc-900/35">
                {view.recent.length === 0 ? (
                  <div className="p-4 text-center text-[11px] text-zinc-500">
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
                      className={`px-2.5 py-1.5 text-[11px] ${
                        ev.task
                          ? "cursor-pointer transition hover:bg-zinc-900"
                          : ""
                      }`}
                    >
                      <div className="flex items-center justify-between gap-1.5 text-[10px] text-zinc-500">
                        <div className="flex items-center gap-1.5">
                          {ev.task && (
                            <span className="font-mono font-semibold text-zinc-300">
                              {ev.task}
                            </span>
                          )}
                          {ev.reconstructed && (
                            <span className="rounded bg-zinc-800 px-1 py-0.2 text-[9px] text-zinc-400">
                              backfilled
                            </span>
                          )}
                        </div>
                        <span>{formatTimestamp(ev.at, settings.timeFormat, nowMs)}</span>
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

          {/* Always-accessible compact message composer */}
          <form
            onSubmit={handleSend}
            className="shrink-0 border-t border-zinc-800/80 bg-zinc-900/50 p-2"
          >
            {settings.showNoAgentBanner && view.presence === "none" && (
              <div
                title="No agent has an active hook (last 10m) or estado wait listener in this project."
                className="mb-1.5 flex items-center gap-1.5 rounded border border-amber-500/25 bg-amber-500/10 px-2 py-1 text-[10px] text-amber-200"
              >
                <AlertTriangle className="h-3 w-3 shrink-0 text-amber-400" />
                <span>
                  No active agent in {view.name} — messages sent here will be
                  queued for the next session.
                </span>
              </div>
            )}
            <RecipientSelector
              agents={agents}
              master={view.master}
              value={messageTo}
              onChange={setMessageTo}
              disabled={sending}
            />
            <div className="flex items-end gap-1.5">
              <textarea
                ref={composerInputRef}
                rows={2}
                value={draft}
                onChange={(e) => setDraft(e.target.value)}
                onKeyDown={(e) => {
                  if (isSendKey(e, settings.sendShortcut)) {
                    e.preventDefault();
                    void handleSend();
                  }
                }}
                placeholder={
                  effectiveRecipient
                    ? settings.sendShortcut === "mod_enter"
                      ? `Message @${effectiveRecipient.handle}… (⌘/Ctrl+Enter to send)`
                      : `Message @${effectiveRecipient.handle}… (Enter to send)`
                    : settings.sendShortcut === "mod_enter"
                      ? "Message agent… (mic or ⌘/Ctrl+Enter to send)"
                      : "Message agent… (mic or Enter to send)"
                }
                className="min-h-[48px] max-h-[180px] flex-1 resize-none rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-2 text-xs leading-relaxed text-zinc-100 placeholder-zinc-500 outline-none transition focus:border-sky-500/70"
              />
              <button
                type="button"
                disabled={sending || listening}
                onClick={() => void handleVoiceMessage()}
                className={`flex h-8 w-8 shrink-0 items-center justify-center rounded-md border transition disabled:opacity-40 ${
                  listening
                    ? "animate-pulse border-rose-500/50 bg-rose-500/20 text-rose-300"
                    : "border-zinc-700/80 bg-zinc-800 text-zinc-200 hover:border-sky-500/50 hover:text-sky-300"
                }`}
                title="Dictate message by voice"
              >
                <Mic className="h-3.5 w-3.5" />
              </button>
              <button
                type="submit"
                disabled={sending || !draft.trim()}
                className="flex h-8 w-8 shrink-0 items-center justify-center rounded-md bg-sky-500 text-zinc-950 transition hover:bg-sky-400 disabled:cursor-not-allowed disabled:opacity-40"
                title="Send message"
              >
                <Send className="h-3.5 w-3.5" />
              </button>
            </div>
          </form>
        </div>
      </div>

      {/* Mobile & narrow-window bottom navigation bar (< lg) */}
      <nav className="flex shrink-0 items-center border-t border-zinc-800/80 bg-zinc-950 px-2 py-1 pb-[max(0.25rem,env(safe-area-inset-bottom))] lg:hidden">
        {(
          [
            {
              id: "board",
              label: "Tasks",
              count: sortedQuestions.length,
              icon: ListTodo,
              active: mobilePane === "board",
              onClick: () => setMobilePane("board"),
            },
            {
              id: "messages",
              label: "Messages",
              count: generalMessages.length,
              icon: MessageSquare,
              active: mobilePane === "side" && rightTab === "messages",
              onClick: () => {
                setRightTab("messages");
                setMobilePane("side");
              },
            },
            {
              id: "agents",
              label: "Agents",
              count:
                activeAgents.length > 0
                  ? activeAgents.length
                  : agents.length > 0
                    ? agents.length
                    : agentMessages.length,
              icon: Users,
              active: mobilePane === "side" && rightTab === "agents",
              onClick: () => {
                setRightTab("agents");
                setMobilePane("side");
              },
            },
            {
              id: "decisions",
              label: "Decisions",
              count: view.decisions.length,
              icon: Scale,
              active: mobilePane === "side" && rightTab === "decisions",
              onClick: () => {
                setRightTab("decisions");
                setMobilePane("side");
              },
            },
            {
              id: "recent",
              label: "Recent",
              count: view.recent.length,
              icon: Clock,
              active: mobilePane === "side" && rightTab === "recent",
              onClick: () => {
                setRightTab("recent");
                setMobilePane("side");
              },
            },
          ] as const
        )
          .filter((tab) => tab.id !== "agents" || showAgentsTab)
          .map((tab) => {
          const Icon = tab.icon;
          return (
            <button
              key={tab.id}
              onClick={tab.onClick}
              className={`flex min-w-0 flex-1 flex-col items-center gap-0.5 rounded-lg px-1 py-1 text-[10px] font-medium transition ${
                tab.active
                  ? "bg-sky-500/15 text-sky-300"
                  : "text-zinc-500 hover:text-zinc-300"
              }`}
            >
              <div className="flex items-center gap-1">
                <Icon className="h-3.5 w-3.5 shrink-0" />
                {tab.count > 0 && (
                  <span
                    className={`font-mono text-[9px] ${
                      tab.id === "board"
                        ? "rounded bg-amber-500/20 px-1 font-semibold text-amber-300"
                        : tab.id === "agents" && activeAgents.length > 0
                          ? "text-emerald-300"
                          : "text-zinc-400"
                    }`}
                  >
                    {tab.count}
                  </span>
                )}
              </div>
              <span className="w-full min-w-0 truncate text-center">
                {tab.label}
              </span>
            </button>
          );
        })}
      </nav>
    </div>
  );
}

interface TaskRowProps {
  refCb: (el: HTMLDivElement | null) => void;
  task: TaskView;
  agents: AgentView[];
  master?: string | null;
  locks: ResourceLockView[];
  threadCount: number;
  fetchedAtMs: number;
  nowMs: number;
  compact: boolean;
  settings: AppSettings;
  focused: boolean;
  isChild?: boolean;
  hasChildren: boolean;
  collapsed: boolean;
  onToggle: () => void;
  onClick: () => void;
}

function TaskRow({
  refCb,
  task,
  agents,
  master,
  locks,
  threadCount,
  fetchedAtMs,
  nowMs,
  compact,
  settings,
  focused,
  isChild = false,
  hasChildren,
  collapsed,
  onToggle,
  onClick,
}: TaskRowProps) {
  const st = statusMeta(task.status);
  const doneLike = task.status === "done" || task.status === "cancelled";
  const liveWork = liveWorkingSecs(task, fetchedAtMs, nowMs);
  const exp = expectBadge(
    task,
    liveWork,
    settings.expectLongMult,
    settings.expectOverdueMult
  );
  const taskLocks = locks.filter(
    (l) => l.resource === task.id || l.resource === `task:${task.id}`
  );

  return (
    <div
      ref={refCb}
      onClick={onClick}
      className={`group flex cursor-pointer items-start gap-2 transition ${
        focused
          ? "bg-sky-500/[0.08] ring-1 ring-inset ring-sky-500/50"
          : "hover:bg-zinc-800/45"
      } ${compact ? "px-2.5 py-1" : "px-3 py-2"} ${isChild ? "pl-7" : ""}`}
    >
      <div className="mt-1 flex shrink-0 items-center gap-1">
        {hasChildren ? (
          <button
            onClick={(e) => {
              e.stopPropagation();
              onToggle();
            }}
            className="rounded p-0.2 text-zinc-500 hover:bg-zinc-800 hover:text-zinc-200"
          >
            {collapsed ? (
              <ChevronRight className="h-3 w-3" />
            ) : (
              <ChevronDown className="h-3 w-3" />
            )}
          </button>
        ) : (
          <span className="inline-block w-3" />
        )}
        <span
          className={`h-1.5 w-1.5 rounded-full ${st.dot}`}
          title={st.label}
        />
      </div>

      <div className="min-w-0 flex-1">
        <div className="flex items-baseline gap-1.5">
          <span className="shrink-0 font-mono text-[11px] font-semibold text-zinc-500">
            {task.id}
          </span>
          {task.priority !== null && task.priority !== undefined && (
            <span
              className={`shrink-0 rounded border px-1 py-0.2 font-mono text-[10px] font-semibold ${
                doneLike
                  ? "border-zinc-800 bg-zinc-900 text-zinc-500"
                  : priorityStyle(task.priority).cls
              }`}
              title={`Priority P${task.priority}`}
            >
              P{task.priority}
            </span>
          )}
          <span
            className={`truncate font-medium ${
              compact ? "text-xs leading-5" : "text-[13px] leading-5"
            } ${doneLike ? "text-zinc-400" : "text-zinc-100"}`}
            title={task.title}
          >
            {task.title}
          </span>
          {(task.description || (task.context && task.context.length > 0)) && (
            <span
              title="Has detailed context — click to read"
              className="inline-flex shrink-0 items-center text-zinc-500"
            >
              <FileText className="h-3 w-3" />
            </span>
          )}
          {task.owner && (
            <AgentBadge
              handle={task.owner}
              agents={agents}
              master={master}
              className={doneLike ? "opacity-65" : ""}
            />
          )}
          {task.offered_to && (
            <span
              title={`Offered by @${normalizeHandle(task.offered_to.from)} to @${normalizeHandle(task.offered_to.to)}${task.offered_to.note ? `: ${task.offered_to.note}` : ""}`}
              className={`inline-flex shrink-0 items-center gap-0.5 rounded border px-1.5 py-0.2 font-mono text-[10px] font-medium ${agentColorStyle(findAgent(agents, task.offered_to.to)?.color).badge}`}
            >
              <span className="opacity-75">offered →</span>
              <span>@{normalizeHandle(task.offered_to.to)}</span>
            </span>
          )}
          {taskLocks.map((l) => (
            <span
              key={l.resource}
              title={`Locked by @${normalizeHandle(l.owner)}${l.reason ? `: ${l.reason}` : ""}`}
              className="inline-flex shrink-0 items-center gap-0.5 rounded border border-amber-500/30 bg-amber-500/10 px-1 py-0.2 font-mono text-[10px] text-amber-300"
            >
              <Lock className="h-2.5 w-2.5" />
              <span>{l.resource}</span>
            </span>
          ))}
          {threadCount > 0 && (
            <span
              title={`${threadCount} message${threadCount === 1 ? "" : "s"} in thread`}
              className="inline-flex shrink-0 items-center gap-0.5 rounded bg-sky-500/15 px-1 py-0.2 font-mono text-[10px] text-sky-300"
            >
              <MessageSquare className="h-2.5 w-2.5" />
              {threadCount}
            </span>
          )}
          {task.ready_to_resume && (
            <span className="inline-flex shrink-0 items-center gap-0.5 rounded bg-emerald-500/15 px-1.5 py-0.2 text-[10px] font-medium text-emerald-300 ring-1 ring-emerald-500/30">
              <Sparkles className="h-2.5 w-2.5" />
              resume
            </span>
          )}
          {task.status === "stalled" && !task.ready_to_resume && task.stall && (
            <span className="shrink-0 rounded bg-amber-500/15 px-1.5 py-0.2 text-[10px] font-medium text-amber-300">
              {task.stall.question
                ? `wait ${task.stall.question}`
                : task.stall.reason}
            </span>
          )}
          {compact && task.msg && !doneLike && (
            <span className="hidden truncate text-[11px] text-zinc-500 xl:inline">
              — {task.msg}
            </span>
          )}
        </div>

        {((!compact && task.msg) || task.slow) && (
          <div className="mt-0.5 space-y-0.5 text-[11px]">
            {!compact && task.msg && (
              <p className="truncate text-zinc-400">{task.msg}</p>
            )}
            {task.slow && (
              <p className="flex items-center gap-1 text-amber-300/90">
                <Turtle className="h-3 w-3 shrink-0" />
                <span className="truncate">{task.slow}</span>
              </p>
            )}
          </div>
        )}
      </div>

      {/* Right badges: expect/overdue, pct, git delivery, age */}
      <div className="mt-0.5 flex shrink-0 items-center gap-1.5">
        {exp && !doneLike && (
          <span
            title={exp.title}
            className={`inline-flex items-center gap-0.5 rounded border px-1.5 py-0.2 font-mono text-[10px] font-medium ${exp.cls}`}
          >
            <Timer className="h-2.5 w-2.5" />
            {exp.label}
          </span>
        )}

        {task.pct !== null && task.status !== "done" && (
          <div className="flex items-center gap-1">
            <div className="h-1 w-10 overflow-hidden rounded-full bg-zinc-800">
              <div
                className="h-full rounded-full bg-sky-400"
                style={{ width: `${task.pct}%` }}
              />
            </div>
            <span className="font-mono text-[10px] text-zinc-400">
              {task.pct}%
            </span>
          </div>
        )}

        {task.commits.length > 0 && (
          <span
            className="inline-flex items-center gap-0.5 rounded bg-zinc-800/90 px-1 py-0.2 font-mono text-[10px] text-zinc-300"
            title={`Commits: ${task.commits.join(", ")}`}
          >
            <GitCommitHorizontal className="h-2.5 w-2.5 text-emerald-400" />
            {task.commits[task.commits.length - 1]}
          </span>
        )}

        {task.pushed && (
          <span
            className="inline-flex items-center rounded bg-zinc-800/90 p-0.5 text-sky-300"
            title={`Pushed to ${task.pushed}`}
          >
            <Globe className="h-2.5 w-2.5" />
          </span>
        )}

        {task.pr && (
          <span className="inline-flex items-center gap-0.5 rounded bg-violet-500/15 px-1 py-0.2 font-mono text-[10px] text-violet-300">
            <GitPullRequest className="h-2.5 w-2.5" />#
            {task.pr.replace(/^#/, "")}
          </span>
        )}

        {task.status === "done" && (
          <span className="inline-flex items-center gap-0.5 font-mono text-[10px] text-zinc-500">
            <CheckCircle2 className="h-3 w-3 text-emerald-500/80" />
            {formatTimestamp(task.updated, settings.timeFormat, nowMs)}
          </span>
        )}
      </div>
    </div>
  );
}
