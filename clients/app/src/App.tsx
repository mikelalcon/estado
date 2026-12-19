import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  Activity,
  AlertTriangle,
  BarChart3,
  Bot,
  Check,
  CheckCircle2,
  ChevronDown,
  CloudOff,
  Crown,
  FileText,
  FolderGit2,
  FolderSearch,
  GitBranch,
  Inbox,
  Kanban,
  LayoutDashboard,
  Loader2,
  LogOut,
  MessageSquare,
  OctagonAlert,
  PanelLeftClose,
  PanelLeftOpen,
  Play,
  Plus,
  QrCode,
  Scale,
  Search,
  Server,
  Settings,
  Sparkles,
  Terminal,
  Wifi,
  X,
} from "lucide-react";
import { AuthScreen } from "./components/AuthScreen";
import { handleAppBack, useBackHandler } from "./lib/backStack";
import {
  markInboxHydrated,
  notifyBlockingItem,
} from "./lib/notify";
import {
  buildAppRoute,
  parseAppRoute,
  resolveTargetProjectId,
  type AppTabKey,
} from "./lib/router";
import { ArtifactsView } from "./components/ArtifactsView";
import { BoardView } from "./components/BoardView";
import { DecisionsView } from "./components/DecisionsView";
import { DeviceApproveView } from "./components/DeviceApproveView";
import { ThreadReadContext } from "./components/EntityChatPanel";
import { InboxView } from "./components/InboxView";
import { InsightsView } from "./components/InsightsView";
import {
  InstanceSettingsView,
  type InstanceSettingsSection,
} from "./components/InstanceSettingsView";
import {
  ArtifactLinkContext,
  QuestionLinkContext,
} from "./components/MarkdownText";
import { OverviewView } from "./components/OverviewView";
import { PairDeviceModal } from "./components/PairDeviceModal";
import { PartyDrawer } from "./components/PartyDrawer";
import { QuickJumpModal } from "./components/QuickJumpModal";
import {
  ENTITY_THREADS_ROOM_ID,
  ENTITY_THREADS_ROOM_SLUG,
  RoomsView,
} from "./components/RoomsView";
import { ServerSwitcher } from "./components/ServerSwitcher";
import { SettingsView } from "./components/SettingsView";
import { TimelineView } from "./components/TimelineView";
import { createDemoTransport, createTransport } from "./transport";
import type { ConnectionState, EstadoTransport } from "./transport/types";
import type {
  AgentRosterEntry,
  Artifact,
  AuthMeResponse,
  CalmInboxResponse,
  CodeMode,
  FolderInspectResponse,
  InboundTrustPolicy,
  Project,
  ProjectOverviewResponse,
  Question,
  SearchHit,
  Task,
} from "./types/estado";

type TabKey = AppTabKey;

const EMPTY_INBOX: CalmInboxResponse = {
  blocking: [],
  ready_fyi: [],
  background: [],
  counts: { blocking: 0, ready_fyi: 0, background: 0, total: 0 },
};

function consumeBootstrapFragment(): string | null {
  if (typeof window === "undefined") return null;
  const rawHash = window.location.hash.startsWith("#")
    ? window.location.hash.slice(1)
    : window.location.hash;
  const hashParams = new URLSearchParams(rawHash);
  const secret = hashParams.get("secret")?.trim() || null;
  if (secret || window.location.pathname === "/bootstrap") {
    window.history.replaceState(null, "", "/");
  }
  return secret;
}

let pendingBootstrapSecret: string | null = consumeBootstrapFragment();

export function App() {
  const [liveTransport] = useState<EstadoTransport>(() => createTransport());
  const [transport, setTransport] = useState<EstadoTransport>(liveTransport);

  const [auth, setAuth] = useState<AuthMeResponse | null>(null);
  const [booting, setBooting] = useState(true);
  const [bootstrapSecretFallback, setBootstrapSecretFallback] = useState<
    string | null
  >(() => pendingBootstrapSecret);
  const [authError, setAuthError] = useState<string | null>(null);
  const [isDeviceRoute, setIsDeviceRoute] = useState<boolean>(
    () =>
      typeof window !== "undefined" && window.location.pathname === "/device",
  );

  const [projects, setProjects] = useState<Project[]>([]);
  const [activeProjectId, setActiveProjectIdState] = useState<string | null>(null);
  const activeProjectIdRef = useRef<string | null>(null);
  const setActiveProjectId = useCallback((next: string | null) => {
    activeProjectIdRef.current = next;
    setActiveProjectIdState(next);
  }, []);
  const refreshSeqRef = useRef(0);
  const [overview, setOverview] = useState<ProjectOverviewResponse | null>(null);
  const [inbox, setInbox] = useState<CalmInboxResponse>(EMPTY_INBOX);
  const [questions, setQuestions] = useState<Question[]>([]);
  const [artifacts, setArtifacts] = useState<Artifact[]>([]);
  const [agents, setAgents] = useState<AgentRosterEntry[]>([]);

  const initialRouteRef = useRef(
    typeof window !== "undefined"
      ? parseAppRoute(window.location.pathname)
      : null,
  );
  const skipNextPushRef = useRef(false);

  const [activeTab, setActiveTab] = useState<TabKey>(
    initialRouteRef.current?.tab ?? "board",
  );
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const [focusQuestionNum, setFocusQuestionNum] = useState<number | null>(null);
  const handleOpenQuestionNum = useCallback((num: number) => {
    setFocusQuestionNum(num);
    setInstanceSettingsOpen(false);
    setActiveTab("inbox");
  }, []);
  const [focusArtifactRef, setFocusArtifactRef] = useState<string | null>(null);
  const handleOpenArtifactNum = useCallback((num: number) => {
    setFocusArtifactRef(`A${num}`);
    setInstanceSettingsOpen(false);
    setActiveTab("artifacts");
  }, []);
  const switchNavigationContext = useCallback(
    (itemProjectId?: string, serverId?: string) => {
      if (
        serverId &&
        transport.setActiveServer &&
        transport.getActiveServerId?.() !== serverId
      ) {
        transport.setActiveServer(serverId);
      }
      if (itemProjectId && itemProjectId !== activeProjectIdRef.current) {
        setActiveProjectId(itemProjectId);
        setSelectedTaskId(null);
        setFocusRoomSlug(null);
        setFocusThreadId(null);
        setFocusArtifactRef(null);
      }
    },
    [setActiveProjectId, transport],
  );
  const handleOpenArtifactRef = useCallback(
    (ref: string, itemProjectId?: string, serverId?: string) => {
      switchNavigationContext(itemProjectId, serverId);
      setFocusArtifactRef(ref);
      setInstanceSettingsOpen(false);
      setActiveTab("artifacts");
    },
    [switchNavigationContext],
  );
  const [focusRoomSlug, setFocusRoomSlug] = useState<string | null>(
    initialRouteRef.current?.roomSlug ?? null,
  );
  const [focusThreadId, setFocusThreadId] = useState<string | null>(
    initialRouteRef.current?.threadId ?? null,
  );

  const [partyOpen, setPartyOpen] = useState(false);
  const [mobileProjectSheetOpen, setMobileProjectSheetOpen] = useState(false);
  const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
  const [pairModalOpen, setPairModalOpen] = useState(false);
  const [searchOpen, setSearchOpen] = useState(false);
  const [instanceSettingsOpen, setInstanceSettingsOpen] = useState(false);
  const [instanceSettingsSection, setInstanceSettingsSection] =
    useState<InstanceSettingsSection>("credentials");

  const openInstanceSettings = (
    sec: InstanceSettingsSection = "credentials",
  ) => {
    setInstanceSettingsSection(sec);
    setInstanceSettingsOpen(true);
  };
  const [pauseBusy, setPauseBusy] = useState(false);

  // Create Project modal state
  const [newProjectOpen, setNewProjectOpen] = useState(false);
  const [newProjFolderPath, setNewProjFolderPath] = useState("");
  const [lastInspectedPath, setLastInspectedPath] = useState("");
  const [folderInspect, setFolderInspect] =
    useState<FolderInspectResponse | null>(null);
  const [folderInspectBusy, setFolderInspectBusy] = useState(false);
  const [folderInspectError, setFolderInspectError] = useState<string | null>(
    null,
  );
  const [newProjName, setNewProjName] = useState("");
  const [newProjNameEdited, setNewProjNameEdited] = useState(false);
  const [newProjSlug, setNewProjSlug] = useState("");
  const [newProjSlugEdited, setNewProjSlugEdited] = useState(false);
  const [newProjDesc, setNewProjDesc] = useState("");
  const [newProjCodeMode, setNewProjCodeMode] = useState<CodeMode>("local_git");
  const [newProjTrustPolicy, setNewProjTrustPolicy] =
    useState<InboundTrustPolicy>("project_members_only");
  const [newProjImportV1, setNewProjImportV1] = useState(true);
  const [newProjBusy, setNewProjBusy] = useState(false);
  const [newProjError, setNewProjError] = useState<string | null>(null);

  const openNewProjectModal = () => {
    setNewProjFolderPath("");
    setLastInspectedPath("");
    setFolderInspect(null);
    setFolderInspectBusy(false);
    setFolderInspectError(null);
    setNewProjName("");
    setNewProjNameEdited(false);
    setNewProjSlug("");
    setNewProjSlugEdited(false);
    setNewProjDesc("");
    setNewProjCodeMode("local_git");
    setNewProjTrustPolicy("project_members_only");
    setNewProjImportV1(true);
    setNewProjError(null);
    setNewProjectOpen(true);
  };

  const handleInspectFolder = async (overridePath?: string) => {
    const rawPath = (overridePath ?? newProjFolderPath).trim();
    if (!rawPath || !transport.inspectFolder) return;
    setFolderInspectBusy(true);
    setFolderInspectError(null);
    try {
      const res = await transport.inspectFolder(rawPath);
      setFolderInspect(res);
      setLastInspectedPath(rawPath);
      if (!newProjNameEdited && res.suggested_name) {
        setNewProjName(res.suggested_name);
      }
      if (!newProjSlugEdited && res.suggested_slug) {
        setNewProjSlug(res.suggested_slug);
      }
    } catch (err) {
      setFolderInspect(null);
      setFolderInspectError(
        err instanceof Error ? err.message : "Failed to inspect folder",
      );
    } finally {
      setFolderInspectBusy(false);
    }
  };

  const slugifyProject = (val: string) =>
    val
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 48);

  const handleCreateProject = async (e: React.FormEvent) => {
    e.preventDefault();
    const name = newProjName.trim();
    if (!name) return;
    setNewProjBusy(true);
    setNewProjError(null);
    try {
      const slug = newProjSlug.trim() || slugifyProject(name) || `project-${Date.now()}`;
      const created = await transport.createProject({
        slug,
        name,
        description: newProjDesc.trim() || undefined,
        root_path: newProjFolderPath.trim() || null,
        code_mode: newProjCodeMode,
        inbound_trust_policy:
          newProjCodeMode === "github"
            ? newProjTrustPolicy
            : "project_members_only",
        import_v1_log: Boolean(folderInspect?.has_v1_log && newProjImportV1),
      });
      setNewProjectOpen(false);
      setActiveProjectId(created.id);
      setSelectedTaskId(null);
      setActiveTab("board");
      await refreshWorkspace(created.id);
    } catch (err) {
      setNewProjError(
        err instanceof Error ? err.message : "Failed to create project",
      );
    } finally {
      setNewProjBusy(false);
    }
  };

  const [connState, setConnState] = useState<ConnectionState>(
    transport.getConnectionState(),
  );
  const [pendingOutbox, setPendingOutbox] = useState<number>(
    transport.getPendingOutboxCount(),
  );

  // Sync transport connection & outbox indicators
  useEffect(() => {
    setConnState(transport.getConnectionState());
    setPendingOutbox(transport.getPendingOutboxCount());
    return transport.subscribeStatus(() => {
      setConnState(transport.getConnectionState());
      setPendingOutbox(transport.getPendingOutboxCount());
    });
  }, [transport]);

  // Track browser Back/Forward navigation (/device and /projects/:slug/:tab/...)
  useEffect(() => {
    const onPopState = () => {
      const path = window.location.pathname;
      setIsDeviceRoute(path === "/device");
      const parsed = parseAppRoute(path);
      if (!parsed) return;
      skipNextPushRef.current = true;
      const matched = projects.find(
        (p) => p.slug === parsed.projectSlug || p.id === parsed.projectSlug,
      );
      if (matched) {
        setActiveProjectId(matched.id);
      }
      setActiveTab(parsed.tab);
      setFocusRoomSlug(parsed.roomSlug);
      setFocusThreadId(parsed.threadId);
    };
    window.addEventListener("popstate", onPopState);
    return () => window.removeEventListener("popstate", onPopState);
  }, [projects]);

  // Initial auth probe (never auto-submit /bootstrap#secret without letting the admin choose a handle)
  const checkAuth = useCallback(
    async (activeTransport: EstadoTransport) => {
      setBooting(true);
      setAuthError(null);
      try {
        const me = await activeTransport.getAuthMe();
        if (me) {
          pendingBootstrapSecret = null;
          setBootstrapSecretFallback(null);
        } else if (pendingBootstrapSecret && !activeTransport.isDemo) {
          setBootstrapSecretFallback(pendingBootstrapSecret);
        }
        setAuth(me);
      } catch (err) {
        setAuth(null);
        setAuthError(
          err instanceof Error
            ? `Server unreachable (${err.message}). Sign in or explore Demo Mode.`
            : "Server unreachable.",
        );
      } finally {
        setBooting(false);
      }
    },
    [],
  );

  useEffect(() => {
    void checkAuth(transport);
  }, [transport, checkAuth]);

  // Load workspace data once authenticated
  const refreshWorkspace = useCallback(
    async (projectIdOverride?: string) => {
      if (!auth) return;
      const seq = ++refreshSeqRef.current;
      try {
        const projList = await transport.listProjects();
        if (seq !== refreshSeqRef.current) return;
        setProjects(projList);
        const prevProjectId = activeProjectIdRef.current;
        const targetId = resolveTargetProjectId({
          projects: projList,
          projectIdOverride,
          currentProjectId: prevProjectId,
          initialRouteSlug: initialRouteRef.current?.projectSlug ?? null,
        });

        if (targetId !== prevProjectId) {
          if (prevProjectId !== null) {
            setFocusRoomSlug(null);
            setFocusThreadId(null);
          }
          setActiveProjectId(targetId);
        }

        const isAggregatedMobile =
          transport.capabilities.multiServer &&
          transport.getActiveServerId?.() === null &&
          Boolean(transport.getAggregatedInbox);

        const inboxPromise = isAggregatedMobile
          ? transport.getAggregatedInbox!()
          : transport.getInbox(targetId ?? undefined);

        if (!targetId) {
          setOverview(null);
          setQuestions([]);
          setArtifacts([]);
          setAgents([]);
          const inbOnly = await inboxPromise;
          if (seq !== refreshSeqRef.current) return;
          setInbox(inbOnly);
          markInboxHydrated(inbOnly.blocking.map((b) => b.id));
          return;
        }

        const [ov, inb, qs, arts, ags] = await Promise.all([
          transport.getProjectOverview(targetId),
          inboxPromise,
          transport.listQuestions(targetId).catch(() => [] as Question[]),
          transport.listArtifacts(targetId).catch(() => [] as Artifact[]),
          transport.listAgents(targetId).catch(() => [] as AgentRosterEntry[]),
        ]);
        if (seq !== refreshSeqRef.current) return;
        setOverview(ov);
        setInbox(inb);
        markInboxHydrated(inb.blocking.map((b) => b.id));
        setQuestions(qs);
        setArtifacts(arts);
        setAgents(ags);
      } catch {
        // Keep last cached state on transient failure
      }
    },
    [auth, setActiveProjectId, transport],
  );

  useEffect(() => {
    if (auth && !isDeviceRoute) {
      void refreshWorkspace();
    }
  }, [auth, isDeviceRoute, activeProjectId, transport, refreshWorkspace]);

  // Real-time SSE stream subscription
  useEffect(() => {
    if (!auth || isDeviceRoute) return;
    return transport.subscribeEvents(activeProjectId ?? undefined, (ev) => {
      if (ev.type === "revoked") {
        setAuth(null);
        setAuthError("Your session was revoked. Please sign in again.");
      } else if (ev.type === "inbox_item") {
        if (ev.item) {
          notifyBlockingItem(ev.item);
        }
        setLiveInboxTick((t) => t + 1);
        void refreshWorkspace();
      } else if (ev.type === "inbox_cleared") {
        setLiveInboxTick((t) => t + 1);
        void refreshWorkspace();
      }
    });
  }, [auth, isDeviceRoute, activeProjectId, transport, refreshWorkspace]);

  // Refresh agent presence & workspace state on SSE reconnect and every 20s while visible
  const prevConnStateRef = useRef<ConnectionState>(connState);
  useEffect(() => {
    const prev = prevConnStateRef.current;
    prevConnStateRef.current = connState;
    if (auth && !isDeviceRoute && prev !== "connected" && connState === "connected") {
      void refreshWorkspace();
    }
  }, [auth, isDeviceRoute, connState, refreshWorkspace]);

  useEffect(() => {
    if (!auth || isDeviceRoute) return;
    const timer = window.setInterval(() => {
      if (document.visibilityState === "visible") {
        void refreshWorkspace();
      }
    }, 20_000);
    return () => window.clearInterval(timer);
  }, [auth, isDeviceRoute, refreshWorkspace]);

  // Keep native desktop tray badge in sync with blocking "Needs You" count
  useEffect(() => {
    const count = Math.max(0, inbox.counts.blocking);
    if (transport.setTrayBadge) {
      void transport.setTrayBadge(count);
      return;
    }
    if (typeof window !== "undefined") {
      const internals = (
        window as unknown as {
          __TAURI_INTERNALS__?: {
            invoke?: (cmd: string, args?: Record<string, unknown>) => Promise<unknown>;
          };
        }
      ).__TAURI_INTERNALS__;
      if (typeof internals?.invoke === "function") {
        void internals.invoke("set_tray_badge", { count }).catch(() => {});
      }
    }
  }, [inbox.counts.blocking, transport]);

  // Global Cmd+K / Ctrl+K, `/` quick-jump, and Escape LIFO back-stack
  useBackHandler(mobileProjectSheetOpen, () => setMobileProjectSheetOpen(false));
  useBackHandler(partyOpen, () => setPartyOpen(false));
  useBackHandler(newProjectOpen, () => setNewProjectOpen(false));
  useBackHandler(instanceSettingsOpen, () => setInstanceSettingsOpen(false));

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setSearchOpen((prev) => !prev);
        return;
      }
      if (e.key === "Escape") {
        if (handleAppBack()) {
          e.preventDefault();
        }
        return;
      }
      const target = e.target as HTMLElement | null;
      const inInput =
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable);
      if (!inInput && !e.metaKey && !e.ctrlKey && !e.altKey && e.key === "/") {
        e.preventDefault();
        setSearchOpen(true);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  // Strictly hide Insights tab whenever insights_count === 0 (78.8)
  const insightsCount = overview?.insights_count ?? 0;
  useEffect(() => {
    if (activeTab === "insights" && insightsCount === 0) {
      setActiveTab("overview");
    }
  }, [activeTab, insightsCount]);

  const activeProject = useMemo(
    () =>
      overview?.project ??
      projects.find((p) => p.id === activeProjectId) ??
      null,
    [overview, projects, activeProjectId],
  );

  // Sync browser URL (/projects/:slug/:tab[/rooms/:room/:thread]) with active view state
  useEffect(() => {
    if (typeof window === "undefined") return;
    if (!auth || isDeviceRoute || !activeProject) return;
    if (window.location.pathname === "/bootstrap") return;

    const nextPath = buildAppRoute({
      projectSlug: activeProject.slug,
      tab: activeTab,
      roomSlug: activeTab === "rooms" ? focusRoomSlug : null,
      threadId: activeTab === "rooms" ? focusThreadId : null,
    });

    if (skipNextPushRef.current) {
      skipNextPushRef.current = false;
      return;
    }

    if (window.location.pathname !== nextPath) {
      if (window.location.pathname === "/" || window.location.pathname === "") {
        window.history.replaceState(null, "", nextPath);
      } else {
        window.history.pushState(null, "", nextPath);
      }
    }
  }, [auth, isDeviceRoute, activeProject, activeTab, focusRoomSlug, focusThreadId]);

  const [liveInboxTick, setLiveInboxTick] = useState(0);

  const awaitingApprovalCount = useMemo(
    () =>
      agents.filter((a) => a.telemetry?.presence_state === "awaiting_approval")
        .length,
    [agents],
  );

  const unreadRoomItems = useMemo(() => {
    if (!activeProjectId) return [];
    const all = [...inbox.blocking, ...inbox.ready_fyi, ...inbox.background];
    return all.filter(
      (item) =>
        item.project_id === activeProjectId &&
        item.read_at_ms === null &&
        item.acked_at_ms === null &&
        item.thread_id !== null &&
        (item.kind === "thread.reply" || item.kind === "message.mention"),
    );
  }, [inbox, activeProjectId]);

  const unreadByThreadId = useMemo(() => {
    const counts: Record<string, number> = {};
    for (const item of unreadRoomItems) {
      if (item.thread_id) {
        counts[item.thread_id] = (counts[item.thread_id] ?? 0) + 1;
      }
    }
    return counts;
  }, [unreadRoomItems]);

  const unreadByRoomId = useMemo(() => {
    const counts: Record<string, number> = {};
    for (const item of unreadRoomItems) {
      const rid =
        typeof item.payload?.room_id === "string" &&
        item.payload.room_id.length > 0
          ? item.payload.room_id
          : ENTITY_THREADS_ROOM_ID;
      counts[rid] = (counts[rid] ?? 0) + 1;
    }
    return counts;
  }, [unreadRoomItems]);

  const handleMarkThreadRead = useCallback(
    async (threadId: string) => {
      const matching = unreadRoomItems.filter((i) => i.thread_id === threadId);
      if (matching.length === 0) return;
      const ids = new Set(matching.map((i) => i.id));
      // Optimistically clear from local inbox state so the sidebar/room/thread badges disappear in 0ms
      setInbox((prev) => {
        const blocking = prev.blocking.filter((i) => !ids.has(i.id));
        const ready_fyi = prev.ready_fyi.filter((i) => !ids.has(i.id));
        const background = prev.background.filter((i) => !ids.has(i.id));
        return {
          blocking,
          ready_fyi,
          background,
          counts: {
            blocking: blocking.length,
            ready_fyi: ready_fyi.length,
            background: background.length,
            total: blocking.length + ready_fyi.length + background.length,
          },
        };
      });
      try {
        await Promise.all(
          matching.map((i) => transport.ackInboxItem(i.id, i.server_id)),
        );
        await refreshWorkspace();
      } catch {
        // Non-fatal: will retry on next open or refresh
      }
    },
    [unreadRoomItems, transport, refreshWorkspace],
  );

  const handleToggleEmergencyBrake = async () => {
    if (!activeProject) return;
    setPauseBusy(true);
    try {
      const nextPaused = !activeProject.paused;
      await transport.setProjectPaused(
        activeProject.id,
        nextPaused,
        nextPaused ? "Emergency Brake engaged by human operator" : undefined,
      );
      await refreshWorkspace(activeProject.id);
    } finally {
      setPauseBusy(false);
    }
  };

  const handleOpenEntityThread = async (task: Task) => {
    if (!activeProjectId) return;
    try {
      const th = await transport.ensureEntityThread(
        activeProjectId,
        "task",
        task.id,
      );
      setFocusRoomSlug(ENTITY_THREADS_ROOM_SLUG);
      setFocusThreadId(th.id);
      setActiveTab("rooms");
    } catch {
      setActiveTab("rooms");
    }
  };

  const handleSelectSearchHit = (hit: SearchHit) => {
    if (hit.entity_kind === "task") {
      setSelectedTaskId(hit.entity_id);
      setActiveTab("board");
    } else if (hit.entity_kind === "epic") {
      setActiveTab("overview");
    } else if (hit.entity_kind === "question") {
      setActiveTab("inbox");
    } else if (hit.entity_kind === "decision") {
      setActiveTab("decisions");
    } else if (hit.entity_kind === "artifact") {
      setFocusArtifactRef(hit.code || hit.entity_id);
      setActiveTab("artifacts");
    } else if (hit.entity_kind === "message") {
      setActiveTab("rooms");
    }
  };

  const handleProjectDeleted = async (deletedId: string) => {
    const remaining = projects.filter((p) => p.id !== deletedId);
    const nextProject = remaining[0] ?? null;
    setSelectedTaskId(null);
    setFocusRoomSlug(null);
    setFocusThreadId(null);
    setFocusArtifactRef(null);
    setActiveProjectId(nextProject?.id ?? null);
    setActiveTab(nextProject ? "board" : "inbox");
    await refreshWorkspace(nextProject?.id);
  };

  const handleEnterDemo = () => {
    const demo = createDemoTransport(liveTransport);
    setTransport(demo);
  };

  const handleExitDemo = () => {
    setTransport(liveTransport);
  };

  const handleLogout = async () => {
    await transport.logout().catch(() => {});
    if (transport.isDemo) {
      setTransport(liveTransport);
    }
    setAuth(null);
  };

  if (booting) {
    return (
      <div className="flex h-full min-h-screen w-full flex-col items-center justify-center gap-2.5 bg-zinc-950 text-xs text-zinc-400">
        <Loader2 className="h-5 w-5 animate-spin text-emerald-400" />
        <span>Connecting to Estado...</span>
      </div>
    );
  }

  if (!auth) {
    return (
      <AuthScreen
        transport={transport}
        connectionError={authError}
        initialBootstrapSecret={bootstrapSecretFallback}
        onAuthenticated={(me) => {
          setBootstrapSecretFallback(null);
          setAuth(me);
        }}
        onEnterDemo={handleEnterDemo}
      />
    );
  }

  if (isDeviceRoute) {
    return (
      <DeviceApproveView
        transport={transport}
        currentPrincipal={auth.principal}
        onGoToWorkspace={() => {
          window.history.pushState(null, "", "/");
          setIsDeviceRoute(false);
        }}
      />
    );
  }

  const openTopTasksCount = (overview?.tasks ?? []).filter(
    (t) =>
      t.parent_task_id === null &&
      t.deleted_at_ms === null &&
      t.status !== "done" &&
      t.status !== "cancelled",
  ).length;

  const selectProject = (projectId: string) => {
    setInstanceSettingsOpen(false);
    setActiveProjectId(projectId);
    setSelectedTaskId(null);
    setFocusRoomSlug(null);
    setFocusThreadId(null);
    setFocusArtifactRef(null);
    if (activeTab === "inbox" || activeTab === "settings") {
      setActiveTab("board");
    }
  };

  const inReviewArtifactsCount = artifacts.filter(
    (a) => a.deleted_at_ms === null && a.status === "in_review",
  ).length;

  const navItems: Array<{
    key: TabKey;
    label: string;
    icon: typeof Inbox;
    badge?: number;
    badgeTone?: "rose" | "amber" | "indigo" | "zinc";
  }> = [
    {
      key: "board",
      label: "Board",
      icon: Kanban,
      badge: openTopTasksCount > 0 ? openTopTasksCount : undefined,
      badgeTone: "zinc",
    },
    {
      key: "inbox",
      label: "Needs You",
      icon: Inbox,
      badge: inbox.counts.blocking > 0 ? inbox.counts.blocking : undefined,
      badgeTone: "rose",
    },
    { key: "overview", label: "Overview", icon: LayoutDashboard },
    {
      key: "rooms",
      label: "Rooms",
      icon: MessageSquare,
      badge: unreadRoomItems.length > 0 ? unreadRoomItems.length : undefined,
      badgeTone: "amber",
    },
    { key: "decisions", label: "Decisions", icon: Scale },
    {
      key: "artifacts",
      label: "Artifacts",
      icon: FileText,
      badge: inReviewArtifactsCount > 0 ? inReviewArtifactsCount : undefined,
      badgeTone: "amber",
    },
    { key: "timeline", label: "Activity", icon: Activity },
    ...(insightsCount > 0
      ? [
          {
            key: "insights" as const,
            label: "Insights",
            icon: BarChart3,
            badge: insightsCount,
            badgeTone: "indigo" as const,
          },
        ]
      : []),
    { key: "settings", label: "Project Settings", icon: Settings },
  ];

  const getProjectSummaryCounts = (p: Project) => {
    const isActive = p.id === activeProjectId;
    let doneCount = p.done_tasks;
    let totalCount = p.total_tasks;
    let openQCount = p.open_questions;
    if (
      totalCount === undefined &&
      isActive &&
      overview?.project.id === p.id
    ) {
      const activeTasks = overview.tasks.filter(
        (t) => t.deleted_at_ms === null && t.status !== "cancelled",
      );
      const parentIds = new Set(
        activeTasks.map((t) => t.parent_task_id).filter(Boolean),
      );
      const leaves = activeTasks.filter(
        (t) => t.parent_task_id !== null || !parentIds.has(t.id),
      );
      doneCount = leaves.filter((t) => t.status === "done").length;
      totalCount = leaves.length;
      openQCount = questions.filter((q) => q.state === "open").length;
    }
    const allDone = (totalCount ?? 0) > 0 && doneCount === totalCount;
    return { doneCount, totalCount, openQCount, allDone };
  };

  const presenceDotClass = (presence?: string) => {
    switch (presence) {
      case "awaiting_approval":
        return "bg-amber-400 animate-approval-pulse";
      case "listening":
        return "bg-emerald-400";
      case "active":
        return "bg-sky-400";
      case "pull_only":
        return "bg-zinc-400";
      default:
        return "bg-zinc-700";
    }
  };

  return (
    <QuestionLinkContext.Provider value={handleOpenQuestionNum}>
    <ArtifactLinkContext.Provider value={handleOpenArtifactNum}>
    <ThreadReadContext.Provider value={handleMarkThreadRead}>
    <div className="flex h-screen w-screen flex-col overflow-hidden bg-zinc-950 text-zinc-100 md:flex-row">
      {/* DESKTOP PERSISTENT APP SIDEBAR (Left Rail) */}
      <aside
        className={`hidden shrink-0 flex-col border-r border-zinc-800/90 bg-zinc-950 md:flex transition-[width] duration-150 ${
          sidebarCollapsed ? "w-14" : "w-[236px]"
        }`}
      >
        {/* Top Brand + Collapse */}
        <div className="flex h-11 shrink-0 items-center justify-between border-b border-zinc-800/80 px-3">
          <div className="flex min-w-0 items-center gap-2">
            <Terminal className="h-4 w-4 shrink-0 text-emerald-400" />
            {!sidebarCollapsed && (
              <span className="truncate text-xs font-semibold tracking-tight text-zinc-100">
                Estado
              </span>
            )}
            {!sidebarCollapsed && transport.isDemo && (
              <button
                type="button"
                onClick={handleExitDemo}
                title="Exit Demo Mode and connect to live server"
                className="inline-flex items-center gap-1 rounded border border-indigo-500/30 bg-indigo-500/10 px-1.5 py-0.5 text-[10px] font-medium text-indigo-300 hover:bg-indigo-500/20"
              >
                <Sparkles className="h-2.5 w-2.5" />
                Demo
              </button>
            )}
          </div>
          <button
            type="button"
            onClick={() => setSidebarCollapsed((c) => !c)}
            title={sidebarCollapsed ? "Expand sidebar" : "Collapse sidebar"}
            className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
          >
            {sidebarCollapsed ? (
              <PanelLeftOpen className="h-3.5 w-3.5" />
            ) : (
              <PanelLeftClose className="h-3.5 w-3.5" />
            )}
          </button>
        </div>

        {/* Multi-Server Switcher (Mobile/Multi-server capability only) */}
        {!sidebarCollapsed && transport.capabilities.multiServer && (
          <div className="border-b border-zinc-800/80 px-2.5 py-2">
            <ServerSwitcher
              transport={transport}
              onServerChanged={() => void refreshWorkspace()}
            />
          </div>
        )}

        {/* Scrollable Sidebar Body: Projects FIRST -> Active Project Views -> Party Roster */}
        <div className="min-h-0 flex-1 space-y-4 overflow-y-auto px-2 py-2.5">
          {/* 1. Projects Selector (Top-level context) */}
          {!sidebarCollapsed && (
            <div>
              <div className="flex items-center justify-between px-2 pb-1">
                <span className="text-[10px] font-medium uppercase tracking-wider text-zinc-500">
                  Projects
                </span>
                <button
                  type="button"
                  onClick={openNewProjectModal}
                  title="New Project"
                  className="rounded p-0.5 text-zinc-500 transition hover:bg-zinc-900 hover:text-zinc-200"
                >
                  <Plus className="h-3.5 w-3.5" />
                </button>
              </div>
              {projects.length === 0 ? (
                <button
                  type="button"
                  onClick={openNewProjectModal}
                  className="mt-1 flex w-full items-center justify-center gap-1.5 rounded-md border border-dashed border-zinc-800 bg-zinc-900/40 px-2.5 py-2 text-xs font-medium text-zinc-300 transition hover:border-zinc-700 hover:bg-zinc-900 hover:text-zinc-100"
                >
                  <Plus className="h-3.5 w-3.5 text-emerald-400" />
                  Create First Project
                </button>
              ) : (
                <div className="space-y-0.5">
                  {projects.map((p) => {
                    const isActive = p.id === activeProjectId;
                    let doneCount = p.done_tasks;
                    let totalCount = p.total_tasks;
                    let openQCount = p.open_questions;
                    if (
                      totalCount === undefined &&
                      isActive &&
                      overview?.project.id === p.id
                    ) {
                      const activeTasks = overview.tasks.filter(
                        (t) =>
                          t.deleted_at_ms === null && t.status !== "cancelled",
                      );
                      const parentIds = new Set(
                        activeTasks
                          .map((t) => t.parent_task_id)
                          .filter(Boolean),
                      );
                      const leaves = activeTasks.filter(
                        (t) => t.parent_task_id !== null || !parentIds.has(t.id),
                      );
                      doneCount = leaves.filter(
                        (t) => t.status === "done",
                      ).length;
                      totalCount = leaves.length;
                      openQCount = questions.filter(
                        (q) => q.state === "open",
                      ).length;
                    }
                    const allDone =
                      (totalCount ?? 0) > 0 && doneCount === totalCount;
                    return (
                      <button
                        key={p.id}
                        type="button"
                        onClick={() => selectProject(p.id)}
                        className={`flex w-full items-center justify-between gap-1.5 rounded-md px-2.5 py-1.5 text-left text-xs transition ${
                          isActive
                            ? "bg-zinc-800/90 font-medium text-zinc-100 ring-1 ring-inset ring-zinc-700/80"
                            : "text-zinc-400 hover:bg-zinc-900/70 hover:text-zinc-200"
                        }`}
                      >
                        <span className="inline-flex min-w-0 items-center gap-1.5">
                          <span
                            className={`h-1.5 w-1.5 shrink-0 rounded-full ${
                              isActive ? "bg-emerald-400" : "bg-zinc-700"
                            }`}
                          />
                          <FolderGit2 className="h-3.5 w-3.5 shrink-0 text-zinc-500" />
                          <span className="truncate">{p.name}</span>
                        </span>
                        <span className="flex shrink-0 items-center gap-1 font-mono text-[10px] tabular-nums">
                          {p.paused && (
                            <span className="rounded bg-rose-500/20 px-1 py-0.2 text-[9px] text-rose-300">
                              PAUSED
                            </span>
                          )}
                          {totalCount !== undefined && totalCount > 0 && (
                            <span
                              title={`${doneCount ?? 0} of ${totalCount} tasks done`}
                              className={
                                allDone ? "text-emerald-400" : "text-zinc-500"
                              }
                            >
                              {doneCount ?? 0}/{totalCount}
                            </span>
                          )}
                          {openQCount !== undefined && openQCount > 0 && (
                            <span
                              title={`${openQCount} open question${openQCount === 1 ? "" : "s"}`}
                              className="rounded bg-amber-500/15 px-1 py-0.2 text-amber-300"
                            >
                              {openQCount}Q
                            </span>
                          )}
                        </span>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          )}

          {/* 2. Active Project Views (Nested under selected project) */}
          <nav className="space-y-0.5">
            {!sidebarCollapsed && (
              <div className="flex items-center justify-between px-2 pb-1">
                <span className="truncate text-[10px] font-medium uppercase tracking-wider text-zinc-500">
                  {activeProject ? activeProject.name : "Views"}
                </span>
                <button
                  type="button"
                  onClick={() => setSearchOpen(true)}
                  title="Quick Jump (Cmd+K / Ctrl+K)"
                  className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-900/60 px-1.5 py-0.2 text-[10px] text-zinc-500 transition hover:border-zinc-700 hover:text-zinc-200"
                >
                  <Search className="h-2.5 w-2.5" />
                  <span className="font-mono">⌘K</span>
                </button>
              </div>
            )}
            {navItems.map((item) => {
              const Icon = item.icon;
              const active = !instanceSettingsOpen && activeTab === item.key;
              return (
                <button
                  key={item.key}
                  type="button"
                  onClick={() => {
                    setInstanceSettingsOpen(false);
                    setActiveTab(item.key);
                  }}
                  title={item.label}
                  className={`relative flex w-full items-center rounded-md py-1.5 text-xs font-medium transition ${
                    sidebarCollapsed
                      ? "justify-center px-0"
                      : "justify-between px-2.5"
                  } ${
                    active
                      ? "bg-zinc-800/90 text-zinc-100"
                      : "text-zinc-400 hover:bg-zinc-900 hover:text-zinc-200"
                  }`}
                >
                  <span className="inline-flex min-w-0 items-center gap-2">
                    <Icon
                      className={`h-3.5 w-3.5 shrink-0 ${
                        item.key === "insights" ? "text-indigo-400" : ""
                      }`}
                    />
                    {!sidebarCollapsed && (
                      <span className="truncate">{item.label}</span>
                    )}
                  </span>
                  {!sidebarCollapsed && item.badge !== undefined && (
                    <span
                      className={`rounded-full px-1.5 py-0.2 font-mono text-[10px] tabular-nums ${
                        item.badgeTone === "indigo"
                          ? "bg-indigo-500/20 text-indigo-300"
                          : item.badgeTone === "amber"
                            ? "bg-amber-500/20 text-amber-300"
                            : item.badgeTone === "zinc"
                              ? "bg-zinc-800 text-zinc-300"
                              : "bg-rose-500/20 text-rose-300"
                      }`}
                    >
                      {item.badge}
                    </span>
                  )}
                  {sidebarCollapsed &&
                    item.badge !== undefined &&
                    item.badgeTone !== "zinc" && (
                      <span
                        className={`absolute right-1.5 top-1 h-1.5 w-1.5 rounded-full ${
                          item.badgeTone === "amber"
                            ? "bg-amber-400"
                            : item.badgeTone === "indigo"
                              ? "bg-indigo-400"
                              : "bg-rose-400"
                        }`}
                      />
                    )}
                </button>
              );
            })}
          </nav>

          {/* Live Agents & Party Roster */}
          {activeProjectId && (
            <div>
              <button
                type="button"
                onClick={() => setPartyOpen((o) => !o)}
                title="Toggle Agents & Party Inspector"
                className={`flex w-full items-center rounded-md py-1 text-[10px] font-medium uppercase tracking-wider text-zinc-500 transition hover:text-zinc-300 ${
                  sidebarCollapsed ? "justify-center px-0" : "justify-between px-2"
                }`}
              >
                <span className="inline-flex items-center gap-1.5">
                  <Bot className="h-3.5 w-3.5 text-emerald-400" />
                  {!sidebarCollapsed && <span>Party ({agents.length})</span>}
                </span>
                {!sidebarCollapsed && (
                  <span className="font-mono text-[10px] text-zinc-600">
                    {partyOpen ? "Hide" : "Manage"}
                  </span>
                )}
              </button>

              {!sidebarCollapsed && (
                <div className="mt-1 space-y-0.5">
                  {agents.length === 0 ? (
                    <button
                      type="button"
                      onClick={() => setPartyOpen(true)}
                      className="flex w-full items-center gap-1.5 rounded-md px-2.5 py-1 text-left text-[11px] text-zinc-500 transition hover:bg-zinc-900 hover:text-zinc-200"
                    >
                      <Plus className="h-3 w-3 text-emerald-400" />
                      Add first BYOA agent
                    </button>
                  ) : (
                    agents.map((entry) => {
                      const pres = entry.telemetry?.presence_state;
                      const pct = entry.telemetry?.short_term_pct;
                      return (
                        <button
                          key={entry.principal_id}
                          type="button"
                          onClick={() => setPartyOpen(true)}
                          className="flex w-full items-center justify-between gap-2 rounded-md px-2.5 py-1 text-left text-[11px] text-zinc-300 transition hover:bg-zinc-900"
                        >
                          <span className="inline-flex min-w-0 items-center gap-2">
                            <span
                              className={`h-2 w-2 shrink-0 rounded-full ${presenceDotClass(pres)}`}
                            />
                            <span className="truncate font-mono">
                              @{entry.handle}
                            </span>
                            {entry.is_coordinator && (
                              <Crown className="h-3 w-3 shrink-0 text-amber-400" />
                            )}
                          </span>
                          {pres === "awaiting_approval" ? (
                            <span className="shrink-0 font-mono text-[9px] text-amber-300">
                              WAIT
                            </span>
                          ) : pct !== null && pct !== undefined ? (
                            <span className="shrink-0 font-mono text-[10px] text-zinc-500 tabular-nums">
                              {pct}%
                            </span>
                          ) : null}
                        </button>
                      );
                    })
                  )}
                </div>
              )}
            </div>
          )}
        </div>

        {/* Bottom Utility Dock: Emergency Brake, Connection/Pair, Account */}
        <div className="shrink-0 space-y-1.5 border-t border-zinc-800/80 p-2">
          {activeProject && (
            <button
              type="button"
              disabled={pauseBusy}
              onClick={() => void handleToggleEmergencyBrake()}
              title={
                activeProject.paused
                  ? "Resume agent dispatches and patrols"
                  : "Emergency Brake: halt agent claims, dispatches & patrols immediately"
              }
              className={`flex w-full items-center rounded-md border py-1.5 text-[11px] font-medium transition ${
                sidebarCollapsed ? "justify-center px-0" : "justify-center gap-1.5 px-2"
              } ${
                activeProject.paused
                  ? "border-rose-500/60 bg-rose-500/20 text-rose-200 hover:bg-rose-500/30"
                  : "border-zinc-800 bg-zinc-900/80 text-zinc-300 hover:border-rose-500/40 hover:text-rose-200"
              }`}
            >
              {activeProject.paused ? (
                <>
                  <Play className="h-3 w-3 shrink-0" />
                  {!sidebarCollapsed && <span>Resume Project</span>}
                </>
              ) : (
                <>
                  <OctagonAlert className="h-3 w-3 shrink-0 text-rose-400" />
                  {!sidebarCollapsed && <span>Emergency Brake</span>}
                </>
              )}
            </button>
          )}

          <div
            className={`flex items-center ${
              sidebarCollapsed ? "flex-col gap-1.5" : "justify-between gap-1"
            }`}
          >
            <div className="flex min-w-0 items-center gap-1.5">
              {connState === "offline" || pendingOutbox > 0 ? (
                <button
                  type="button"
                  onClick={() => void transport.flushOutbox()}
                  title="Offline queue — click to retry flush"
                  className="inline-flex items-center gap-1 rounded border border-amber-500/40 bg-amber-500/10 px-1.5 py-0.5 font-mono text-[10px] text-amber-200"
                >
                  <CloudOff className="h-3 w-3" />
                  {!sidebarCollapsed &&
                    (pendingOutbox > 0 ? `${pendingOutbox}` : "off")}
                </button>
              ) : (
                <span
                  title={`SSE ${connState}`}
                  className="inline-flex items-center text-emerald-400/80"
                >
                  <Wifi className="h-3.5 w-3.5" />
                </span>
              )}
              {!sidebarCollapsed && (
                <span className="truncate font-mono text-[11px] text-zinc-400">
                  @{auth.principal.handle}
                </span>
              )}
            </div>

            <div className="flex items-center gap-1">
              <button
                type="button"
                onClick={() => {
                  if (instanceSettingsOpen) {
                    setInstanceSettingsOpen(false);
                  } else {
                    openInstanceSettings("credentials");
                  }
                }}
                title="Instance & Account Settings (tokens, linked accounts, invites, passkeys)"
                className={`rounded p-1 transition ${
                  instanceSettingsOpen
                    ? "bg-indigo-500/20 text-indigo-300"
                    : "text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
                }`}
              >
                <Server className="h-3.5 w-3.5" />
              </button>
              {transport.capabilities.canGeneratePairCode && (
                <button
                  type="button"
                  onClick={() => setPairModalOpen(true)}
                  title="Pair mobile device via 5-minute QR code"
                  className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
                >
                  <QrCode className="h-3.5 w-3.5" />
                </button>
              )}
              <button
                type="button"
                onClick={() => void handleLogout()}
                title={`Sign out @${auth.principal.handle}`}
                className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
              >
                <LogOut className="h-3.5 w-3.5" />
              </button>
            </div>
          </div>
        </div>
      </aside>

      {/* MOBILE ROOMY TOP HEADER + TOUCH NAV (< md only) */}
      <header className="flex shrink-0 flex-col border-b border-zinc-800/90 bg-zinc-950 pt-[env(safe-area-inset-top)] md:hidden">
        {/* Primary Top Bar: ServerSwitcher + Thumb-friendly Project Picker + 44px Action Buttons */}
        <div className="flex min-h-14 items-center gap-2 px-3 py-1.5">
          {transport.capabilities.multiServer && (
            <ServerSwitcher
              transport={transport}
              onServerChanged={() => void refreshWorkspace()}
            />
          )}

          {(() => {
            const activeCounts = activeProject
              ? getProjectSummaryCounts(activeProject)
              : null;
            return (
              <button
                type="button"
                onClick={() => setMobileProjectSheetOpen(true)}
                aria-label="Switch project"
                className="flex min-h-[44px] min-w-0 flex-1 items-center justify-between gap-2 rounded-lg border border-zinc-800 bg-zinc-900/90 px-3 text-left text-sm font-medium text-zinc-100 transition active:bg-zinc-800"
              >
                <span className="flex min-w-0 items-center gap-2">
                  <FolderGit2 className="h-4 w-4 shrink-0 text-emerald-400" />
                  <span className="truncate">
                    {activeProject ? activeProject.name : "Projects"}
                  </span>
                </span>
                <span className="flex shrink-0 items-center gap-1.5">
                  {activeCounts &&
                    activeCounts.totalCount !== undefined &&
                    activeCounts.totalCount > 0 && (
                      <span
                        className={`font-mono text-[11px] tabular-nums ${
                          activeCounts.allDone
                            ? "text-emerald-400"
                            : "text-zinc-400"
                        }`}
                      >
                        {activeCounts.doneCount ?? 0}/{activeCounts.totalCount}
                      </span>
                    )}
                  {activeCounts &&
                    activeCounts.openQCount !== undefined &&
                    activeCounts.openQCount > 0 && (
                      <span className="rounded bg-amber-500/15 px-1.5 py-0.5 font-mono text-[10px] font-medium text-amber-300 tabular-nums">
                        {activeCounts.openQCount}Q
                      </span>
                    )}
                  <ChevronDown className="h-4 w-4 shrink-0 text-zinc-400" />
                </span>
              </button>
            );
          })()}

          <div className="flex shrink-0 items-center gap-1.5">
            {activeProjectId && (
              <button
                type="button"
                onClick={() => setSearchOpen(true)}
                title="Search project"
                aria-label="Search project"
                className="inline-flex min-h-[44px] min-w-[44px] items-center justify-center rounded-lg border border-zinc-800 bg-zinc-900 text-zinc-300 transition active:bg-zinc-800"
              >
                <Search className="h-4 w-4" />
              </button>
            )}
            <button
              type="button"
              onClick={() => setPartyOpen((o) => !o)}
              title="Agents & Party"
              aria-label="Agents & Party"
              className="relative inline-flex min-h-[44px] min-w-[44px] items-center justify-center rounded-lg border border-zinc-800 bg-zinc-900 text-zinc-300 transition active:bg-zinc-800"
            >
              <Bot className="h-4 w-4 text-emerald-400" />
              {awaitingApprovalCount > 0 && (
                <span className="absolute right-1.5 top-1.5 h-2 w-2 rounded-full bg-amber-400 animate-approval-pulse" />
              )}
            </button>
            <button
              type="button"
              onClick={() => {
                if (instanceSettingsOpen) {
                  setInstanceSettingsOpen(false);
                } else {
                  openInstanceSettings("credentials");
                }
              }}
              title="Instance & Account Settings"
              aria-label="Instance & Account Settings"
              className={`inline-flex min-h-[44px] min-w-[44px] items-center justify-center rounded-lg border transition active:bg-zinc-800 ${
                instanceSettingsOpen
                  ? "border-indigo-500/50 bg-indigo-500/20 text-indigo-300"
                  : "border-zinc-800 bg-zinc-900 text-zinc-300"
              }`}
            >
              <Server className="h-4 w-4" />
            </button>
            <button
              type="button"
              onClick={() => void handleLogout()}
              title={`Sign out @${auth.principal.handle}`}
              aria-label="Sign out"
              className="inline-flex min-h-[44px] min-w-[44px] items-center justify-center rounded-lg border border-zinc-800 bg-zinc-900 text-zinc-400 transition active:bg-zinc-800"
            >
              <LogOut className="h-4 w-4" />
            </button>
          </div>
        </div>

        {/* Secondary Scrollable Touch Navigation Bar */}
        <nav className="flex items-center gap-1 overflow-x-auto border-t border-zinc-900 px-2.5 py-1.5">
          {navItems.map((item) => {
            const Icon = item.icon;
            const active = !instanceSettingsOpen && activeTab === item.key;
            return (
              <button
                key={item.key}
                type="button"
                onClick={() => {
                  setInstanceSettingsOpen(false);
                  setActiveTab(item.key);
                }}
                className={`relative inline-flex min-h-[38px] shrink-0 items-center gap-1.5 rounded-lg px-3 text-xs font-medium transition ${
                  active
                    ? "bg-zinc-800 text-zinc-100"
                    : "text-zinc-400 active:bg-zinc-900"
                }`}
              >
                <Icon
                  className={`h-3.5 w-3.5 shrink-0 ${
                    item.key === "insights" ? "text-indigo-400" : ""
                  }`}
                />
                <span>{item.label}</span>
                {item.badge !== undefined && (
                  <span
                    className={`rounded-full px-1.5 py-0.2 font-mono text-[10px] tabular-nums ${
                      item.badgeTone === "rose"
                        ? "bg-rose-500/20 text-rose-300"
                        : item.badgeTone === "amber"
                          ? "bg-amber-500/20 text-amber-300"
                          : item.badgeTone === "indigo"
                            ? "bg-indigo-500/20 text-indigo-300"
                            : "bg-zinc-700/80 text-zinc-200"
                    }`}
                  >
                    {item.badge}
                  </span>
                )}
              </button>
            );
          })}
        </nav>
      </header>

      {/* MOBILE PROJECTS BOTTOM SHEET (< md only) */}
      {mobileProjectSheetOpen && (
        <div
          className="fixed inset-0 z-50 flex flex-col justify-end bg-black/70 backdrop-blur-xs md:hidden"
          onClick={() => setMobileProjectSheetOpen(false)}
        >
          <div
            className="flex max-h-[82dvh] flex-col rounded-t-2xl border-t border-zinc-800 bg-zinc-950 pb-[env(safe-area-inset-bottom)] shadow-2xl"
            onClick={(e) => e.stopPropagation()}
          >
            <div className="mx-auto mt-2.5 h-1 w-10 shrink-0 rounded-full bg-zinc-700" />
            <div className="flex shrink-0 items-center justify-between border-b border-zinc-800/80 px-4 py-2.5">
              <div className="flex items-center gap-2">
                <span className="text-sm font-semibold text-zinc-100">
                  Projects
                </span>
                <span className="rounded-full bg-zinc-800 px-2 py-0.5 font-mono text-[11px] text-zinc-300 tabular-nums">
                  {projects.length}
                </span>
              </div>
              <button
                type="button"
                onClick={() => setMobileProjectSheetOpen(false)}
                aria-label="Close project picker"
                className="inline-flex min-h-[44px] min-w-[44px] items-center justify-center rounded-lg text-zinc-400 active:bg-zinc-900 active:text-zinc-100"
              >
                <X className="h-5 w-5" />
              </button>
            </div>

            <div className="min-h-0 flex-1 space-y-2 overflow-y-auto p-3">
              {projects.length === 0 ? (
                <div className="rounded-xl border border-dashed border-zinc-800 bg-zinc-900/30 px-4 py-8 text-center text-xs text-zinc-400">
                  No projects yet. Tap below to create your first project.
                </div>
              ) : (
                projects.map((p) => {
                  const isActive = p.id === activeProjectId;
                  const { doneCount, totalCount, openQCount, allDone } =
                    getProjectSummaryCounts(p);
                  return (
                    <button
                      key={p.id}
                      type="button"
                      onClick={() => {
                        selectProject(p.id);
                        setMobileProjectSheetOpen(false);
                      }}
                      className={`flex min-h-[56px] w-full items-center justify-between gap-3 rounded-xl border px-3.5 py-2.5 text-left transition ${
                        isActive
                          ? "border-emerald-500/45 bg-zinc-900 text-zinc-100"
                          : "border-zinc-800/90 bg-zinc-900/40 text-zinc-300 active:bg-zinc-900"
                      }`}
                    >
                      <div className="flex min-w-0 items-center gap-3">
                        <span
                          className={`h-2.5 w-2.5 shrink-0 rounded-full ${
                            isActive ? "bg-emerald-400" : "bg-zinc-700"
                          }`}
                        />
                        <div className="min-w-0">
                          <div className="truncate text-sm font-medium text-zinc-100">
                            {p.name}
                          </div>
                          <div className="truncate font-mono text-[11px] text-zinc-500">
                            {p.slug}
                          </div>
                        </div>
                      </div>

                      <div className="flex shrink-0 items-center gap-2">
                        {p.paused && (
                          <span className="rounded bg-rose-500/20 px-1.5 py-0.5 font-mono text-[10px] text-rose-300">
                            PAUSED
                          </span>
                        )}
                        {totalCount !== undefined && totalCount > 0 && (
                          <span
                            className={`rounded border border-zinc-800 bg-zinc-950 px-2 py-0.5 font-mono text-xs tabular-nums ${
                              allDone ? "text-emerald-400" : "text-zinc-300"
                            }`}
                          >
                            {doneCount ?? 0}/{totalCount}
                          </span>
                        )}
                        {openQCount !== undefined && openQCount > 0 && (
                          <span className="rounded bg-amber-500/15 px-1.5 py-0.5 font-mono text-xs font-medium text-amber-300 tabular-nums">
                            {openQCount}Q
                          </span>
                        )}
                        {isActive && (
                          <Check className="h-5 w-5 shrink-0 text-emerald-400" />
                        )}
                      </div>
                    </button>
                  );
                })
              )}
            </div>

            <div className="shrink-0 border-t border-zinc-800/80 p-3">
              <button
                type="button"
                onClick={() => {
                  setMobileProjectSheetOpen(false);
                  openNewProjectModal();
                }}
                className="flex min-h-[48px] w-full items-center justify-center gap-2 rounded-xl bg-zinc-100 px-4 text-sm font-medium text-zinc-950 transition active:bg-white"
              >
                <Plus className="h-4 w-4" />
                New Project
              </button>
            </div>
          </div>
        </div>
      )}

      {/* MAIN WORKSPACE + DOCKED RIGHT PARTY PANE */}
      <div className="flex min-h-0 min-w-0 flex-1 flex-col overflow-hidden">
        {/* EMERGENCY BRAKE ACTIVE BANNER (78.8) */}
        {activeProject?.paused && (
          <div className="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-rose-500/40 bg-rose-950/70 px-4 py-2 text-xs text-rose-100">
            <div className="flex items-center gap-2">
              <OctagonAlert className="h-4 w-4 shrink-0 text-rose-400" />
              <span className="font-medium">Emergency Brake Active:</span>
              <span className="text-rose-200/90">
                {activeProject.paused_reason ||
                  "Agent claims, dispatches, fan-outs, and patrols are halted (HTTP 423)."}
              </span>
            </div>
            <button
              type="button"
              disabled={pauseBusy}
              onClick={() => void handleToggleEmergencyBrake()}
              className="inline-flex items-center gap-1 rounded-md bg-rose-500 px-2.5 py-1 text-[11px] font-medium text-white hover:bg-rose-400"
            >
              <Play className="h-3 w-3" />
              Resume Operations
            </button>
          </div>
        )}

        <div className="flex min-h-0 flex-1 overflow-hidden">
          {/* FULL-BLEED ACTIVE VIEWPORT */}
          <main className="min-h-0 min-w-0 flex-1 overflow-y-auto">
            {instanceSettingsOpen ? (
              <InstanceSettingsView
                transport={transport}
                currentPrincipal={auth.principal}
                serverRole={auth.server_role}
                projects={projects}
                initialSection={instanceSettingsSection}
                onOpenPairModal={
                  transport.capabilities.canGeneratePairCode
                    ? () => setPairModalOpen(true)
                    : undefined
                }
                onRefresh={() => refreshWorkspace()}
              />
            ) : (
              <>
            {activeTab === "inbox" && (
              <InboxView
                transport={transport}
                projectId={activeProjectId ?? ""}
                inbox={inbox}
                questions={questions}
                currentPrincipal={auth.principal}
                agents={agents}
                liveTick={liveInboxTick}
                onRefresh={() => refreshWorkspace()}
                onOpenThread={(tid, itemProjectId, roomSlugOrId, serverId) => {
                  switchNavigationContext(itemProjectId, serverId);
                  setFocusRoomSlug(roomSlugOrId ?? null);
                  setFocusThreadId(tid);
                  setInstanceSettingsOpen(false);
                  setActiveTab("rooms");
                }}
                onOpenTask={(tid, itemProjectId, serverId) => {
                  switchNavigationContext(itemProjectId, serverId);
                  setSelectedTaskId(tid);
                  setInstanceSettingsOpen(false);
                  setActiveTab("board");
                }}
                onOpenArtifact={handleOpenArtifactRef}
                focusQuestionNum={focusQuestionNum}
                onFocusQuestionHandled={() => setFocusQuestionNum(null)}
              />
            )}

            {activeTab === "overview" && overview && (
              <OverviewView
                transport={transport}
                overview={overview}
                currentPrincipal={auth.principal}
                agents={agents}
                liveTick={liveInboxTick}
                onRefresh={() => refreshWorkspace()}
                onOpenTask={(tid) => {
                  setSelectedTaskId(tid);
                  setActiveTab("board");
                }}
              />
            )}

            {activeTab === "board" && activeProjectId && overview && (
              <BoardView
                transport={transport}
                projectId={activeProjectId}
                tasks={overview.tasks}
                epics={overview.epics}
                questions={questions}
                artifacts={artifacts}
                agents={agents}
                currentPrincipal={auth.principal}
                liveTick={liveInboxTick}
                selectedTaskId={selectedTaskId}
                onSelectTask={setSelectedTaskId}
                onRefresh={() => refreshWorkspace()}
                onOpenSearch={() => setSearchOpen(true)}
                onOpenEntityThread={(t) => void handleOpenEntityThread(t)}
              />
            )}

            {activeTab === "rooms" && activeProjectId && (
              <RoomsView
                key={activeProjectId}
                transport={transport}
                projectId={activeProjectId}
                currentPrincipal={auth.principal}
                agents={agents}
                questions={questions}
                initialRoomSlug={focusRoomSlug}
                initialThreadId={focusThreadId}
                unreadByRoomId={unreadByRoomId}
                unreadByThreadId={unreadByThreadId}
                liveTick={liveInboxTick}
                onMarkThreadRead={(tid) => void handleMarkThreadRead(tid)}
                onLocationChange={(roomSlug, threadId) => {
                  setFocusRoomSlug(roomSlug);
                  setFocusThreadId(threadId);
                }}
                onRefreshProject={() => refreshWorkspace()}
              />
            )}

            {activeTab === "decisions" && activeProjectId && overview && (
              <DecisionsView
                transport={transport}
                projectId={activeProjectId}
                currentPrincipal={auth.principal}
                agents={agents}
                epics={overview.epics}
                tasks={overview.tasks}
                questions={questions}
                liveTick={liveInboxTick}
                onRefreshProject={() => refreshWorkspace()}
                onOpenTask={(tid) => {
                  setSelectedTaskId(tid);
                  setActiveTab("board");
                }}
              />
            )}

            {activeTab === "artifacts" && activeProjectId && overview && (
              <ArtifactsView
                key={activeProjectId}
                transport={transport}
                projectId={activeProjectId}
                currentPrincipal={auth.principal}
                agents={agents}
                tasks={overview.tasks}
                epics={overview.epics}
                questions={questions}
                liveTick={liveInboxTick}
                focusArtifactRef={focusArtifactRef}
                onFocusArtifactHandled={() => setFocusArtifactRef(null)}
                onRefreshProject={() => refreshWorkspace()}
                onOpenTask={(tid) => {
                  setSelectedTaskId(tid);
                  setActiveTab("board");
                }}
                onOpenEpic={() => setActiveTab("overview")}
                onOpenQuestionNum={handleOpenQuestionNum}
                onOpenDecisions={() => setActiveTab("decisions")}
              />
            )}

            {activeTab === "timeline" && activeProjectId && (
              <TimelineView
                transport={transport}
                projectId={activeProjectId}
                currentPrincipal={auth.principal}
                agents={agents}
                liveTick={liveInboxTick}
                onOpenTask={(tid) => {
                  setSelectedTaskId(tid);
                  setActiveTab("board");
                }}
              />
            )}

            {activeTab === "insights" && activeProjectId && insightsCount > 0 && (
              <InsightsView transport={transport} projectId={activeProjectId} />
            )}

            {activeTab === "settings" && activeProject && (
              <SettingsView
                transport={transport}
                project={activeProject}
                currentPrincipal={auth.principal}
                agents={agents}
                insightsCount={insightsCount}
                onRefresh={() => refreshWorkspace(activeProject.id)}
                onOpenInsights={() => setActiveTab("insights")}
                onOpenInstanceSettings={(sec) => openInstanceSettings(sec)}
                onProjectDeleted={handleProjectDeleted}
              />
            )}

            {!activeProject && activeTab !== "inbox" && (
              <div className="flex h-full items-center justify-center p-6">
                <div className="max-w-sm space-y-3 rounded-xl border border-dashed border-zinc-800 bg-zinc-900/25 p-6 text-center">
                  <FolderGit2 className="mx-auto h-6 w-6 text-zinc-500" />
                  <div className="text-sm font-medium text-zinc-200">
                    No projects yet
                  </div>
                  <p className="text-xs text-zinc-500">
                    Create your first project to organize milestones, epics,
                    tasks, BYOA agents, and quality gates.
                  </p>
                  <button
                    type="button"
                    onClick={openNewProjectModal}
                    className="inline-flex items-center gap-1.5 rounded-md bg-zinc-100 px-3.5 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white"
                  >
                    <Plus className="h-3.5 w-3.5" />
                    Create First Project
                  </button>
                </div>
              </div>
            )}
              </>
            )}
          </main>

          {/* DOCKED RIGHT PARTY PANEL (desktop split pane / mobile slide-over) */}
          {partyOpen && activeProjectId && (
            <PartyDrawer
              transport={transport}
              projectId={activeProjectId}
              projectName={activeProject?.name}
              projectRootPath={activeProject?.root_path ?? null}
              agents={agents}
              onClose={() => setPartyOpen(false)}
              onRefresh={() => refreshWorkspace()}
            />
          )}
        </div>
      </div>

      {/* MODALS */}
      {newProjectOpen && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 px-4 backdrop-blur-xs">
          <div className="w-full max-w-md rounded-xl border border-zinc-800 bg-zinc-950 p-5 shadow-2xl">
            <div className="mb-3 flex items-center justify-between">
              <span className="flex items-center gap-2 text-sm font-medium text-zinc-100">
                <FolderGit2 className="h-4 w-4 text-emerald-400" />
                New Project
              </span>
              <button
                type="button"
                onClick={() => setNewProjectOpen(false)}
                className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            {newProjError && (
              <div className="mb-3 flex items-center gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
                <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
                {newProjError}
              </div>
            )}

            <form onSubmit={handleCreateProject} className="space-y-3">
              <div className="space-y-1.5 rounded-lg border border-zinc-800/90 bg-zinc-900/40 p-3">
                <div className="flex items-center justify-between gap-2">
                  <label className="text-[11px] font-medium text-zinc-300">
                    Local Folder / Git Repo Path
                  </label>
                  <span className="text-[10px] text-zinc-500">optional</span>
                </div>
                <div className="flex items-center gap-1.5">
                  <input
                    type="text"
                    autoFocus
                    value={newProjFolderPath}
                    onChange={(e) => {
                      const next = e.target.value;
                      setNewProjFolderPath(next);
                      if (!next.trim()) {
                        setFolderInspect(null);
                        setFolderInspectError(null);
                        setLastInspectedPath("");
                      }
                    }}
                    onBlur={() => {
                      const trimmed = newProjFolderPath.trim();
                      if (
                        trimmed &&
                        trimmed !== lastInspectedPath &&
                        !folderInspectBusy
                      ) {
                        void handleInspectFolder(trimmed);
                      }
                    }}
                    placeholder="~/projects/my-repo"
                    className="min-w-0 flex-1 rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                  />
                  {transport.inspectFolder && (
                    <button
                      type="button"
                      disabled={folderInspectBusy || !newProjFolderPath.trim()}
                      onClick={() => void handleInspectFolder()}
                      className="inline-flex shrink-0 items-center gap-1 rounded-lg border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-[11px] font-medium text-zinc-200 transition hover:border-zinc-600 hover:bg-zinc-800 disabled:opacity-40"
                    >
                      {folderInspectBusy ? (
                        <Loader2 className="h-3 w-3 animate-spin" />
                      ) : (
                        <FolderSearch className="h-3 w-3 text-emerald-400" />
                      )}
                      Inspect
                    </button>
                  )}
                </div>

                {folderInspectError && (
                  <div className="flex items-center gap-1.5 pt-0.5 text-[11px] text-amber-300">
                    <AlertTriangle className="h-3 w-3 shrink-0" />
                    <span>{folderInspectError}</span>
                  </div>
                )}

                {folderInspect && (
                  <div className="space-y-1.5 pt-1">
                    <div className="flex flex-wrap items-center gap-1.5">
                      {!folderInspect.exists || !folderInspect.is_dir ? (
                        <span className="inline-flex items-center gap-1 rounded border border-amber-500/40 bg-amber-500/10 px-2 py-0.5 text-[10px] font-medium text-amber-200">
                          <AlertTriangle className="h-3 w-3 shrink-0 text-amber-400" />
                          Folder not found on server
                        </span>
                      ) : (
                        <>
                          {folderInspect.is_git_repo && (
                            <span className="inline-flex items-center gap-1 rounded border border-emerald-500/35 bg-emerald-500/10 px-2 py-0.5 text-[10px] font-medium text-emerald-300">
                              <GitBranch className="h-2.5 w-2.5" />
                              Git repo
                            </span>
                          )}
                          {folderInspect.has_v1_log && (
                            <span className="inline-flex items-center gap-1 rounded border border-sky-500/35 bg-sky-500/10 px-2 py-0.5 text-[10px] font-medium leading-snug text-sky-300">
                              <CheckCircle2 className="h-2.5 w-2.5 shrink-0" />
                              <span>
                                v1 .estado/log detected (stays untouched)
                                {folderInspect.v1_preview
                                  ? ` — ${folderInspect.v1_preview.tasks_open} open / ${folderInspect.v1_preview.tasks_total} tasks, ${folderInspect.v1_preview.questions_open} open Q#, ${folderInspect.v1_preview.decisions_total} decisions`
                                  : ""}
                              </span>
                            </span>
                          )}
                          {folderInspect.detected_commands.map((cmd) => (
                            <span
                              key={cmd}
                              className="inline-flex items-center gap-1 rounded border border-zinc-700/80 bg-zinc-950 px-2 py-0.5 font-mono text-[10px] text-zinc-300"
                            >
                              <Terminal className="h-2.5 w-2.5 text-zinc-500" />
                              {cmd}
                            </span>
                          ))}
                        </>
                      )}
                    </div>
                    {folderInspect.exists &&
                      folderInspect.is_dir &&
                      folderInspect.has_v1_log && (
                        <label className="mt-1.5 flex cursor-pointer items-start gap-2 rounded-md border border-sky-500/25 bg-sky-500/[0.06] px-2.5 py-2 transition hover:border-sky-500/40">
                          <input
                            type="checkbox"
                            checked={newProjImportV1}
                            onChange={(e) => setNewProjImportV1(e.target.checked)}
                            className="mt-0.5 h-3.5 w-3.5 shrink-0 rounded border-zinc-700 bg-zinc-950 accent-sky-400"
                          />
                          <span className="min-w-0 space-y-0.5">
                            <span className="block text-[11px] font-medium text-zinc-100">
                              Import v1 tasks, questions &amp; decisions into v2
                            </span>
                            <span className="block text-[10px] text-zinc-400">
                              Read-only &amp; idempotent — your v1 .estado/log
                              stays untouched.
                            </span>
                          </span>
                        </label>
                      )}
                    {folderInspect.resolved_path &&
                      folderInspect.resolved_path !== newProjFolderPath.trim() && (
                        <div className="truncate font-mono text-[10px] text-zinc-500">
                          → {folderInspect.resolved_path}
                        </div>
                      )}
                  </div>
                )}
              </div>

              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  Project Name
                </label>
                <input
                  type="text"
                  required
                  value={newProjName}
                  onChange={(e) => {
                    const next = e.target.value;
                    setNewProjNameEdited(true);
                    setNewProjName(next);
                    if (!newProjSlugEdited) setNewProjSlug(slugifyProject(next));
                  }}
                  placeholder="e.g. Estado Core"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>

              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">Slug</label>
                <input
                  type="text"
                  required
                  value={newProjSlug}
                  onChange={(e) => {
                    setNewProjSlugEdited(true);
                    setNewProjSlug(e.target.value);
                  }}
                  placeholder="estado-core"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>

              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  Description (optional)
                </label>
                <input
                  type="text"
                  value={newProjDesc}
                  onChange={(e) => setNewProjDesc(e.target.value)}
                  placeholder="Short project summary..."
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>

              <div
                className={`grid grid-cols-1 gap-2.5 ${
                  newProjCodeMode === "github" ? "sm:grid-cols-2" : ""
                }`}
              >
                <div className="space-y-1">
                  <label className="text-[11px] font-medium text-zinc-300">
                    Code Mode
                  </label>
                  <select
                    value={newProjCodeMode}
                    onChange={(e) =>
                      setNewProjCodeMode(e.target.value as CodeMode)
                    }
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value="local_git">Local Git</option>
                    <option value="github">GitHub (PRs &amp; branches)</option>
                  </select>
                  <p className="text-[10px] leading-snug text-zinc-500">
                    {newProjCodeMode === "local_git"
                      ? "Work stays on local git branches/worktrees (optional manual push). GitHub/Linear sync & trust settings can be configured anytime in Settings."
                      : "Agents push task branches and open Draft PRs on GitHub for collaboration."}
                  </p>
                </div>

                {newProjCodeMode === "github" && (
                  <div className="space-y-1">
                    <label className="text-[11px] font-medium text-zinc-300">
                      External Sync Trust
                    </label>
                    <select
                      value={newProjTrustPolicy}
                      onChange={(e) =>
                        setNewProjTrustPolicy(
                          e.target.value as InboundTrustPolicy,
                        )
                      }
                      className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-2.5 py-2 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                    >
                      <option value="project_members_only">
                        Project members only (Safe)
                      </option>
                      <option value="repo_collaborators">
                        Repo collaborators &amp; owners
                      </option>
                      <option value="outbound_only">
                        Outbound push only (ignore inbound)
                      </option>
                    </select>
                    <p className="text-[10px] leading-snug text-zinc-500">
                      {newProjTrustPolicy === "project_members_only"
                        ? "Prompt-injection guard: agents only read GitHub/Linear edits from Estado members; others are quarantined."
                        : newProjTrustPolicy === "repo_collaborators"
                          ? "Agents may read GitHub/Linear edits from repo collaborators & owners; outside commenters are quarantined."
                          : "Estado pushes status out to GitHub/Linear but never imports external comments back to agents."}
                    </p>
                    <p className="text-[10px] leading-snug text-zinc-400">
                      Link your GitHub account in{" "}
                      <span className="font-medium text-zinc-300">
                        Settings → Linked Accounts
                      </span>{" "}
                      so{" "}
                      <span className="font-mono text-zinc-300">
                        Project members only
                      </span>{" "}
                      recognizes your edits.
                    </p>
                  </div>
                )}
              </div>

              <div className="flex justify-end gap-2 pt-1">
                <button
                  type="button"
                  onClick={() => setNewProjectOpen(false)}
                  className="rounded-lg border border-zinc-800 px-3 py-1.5 text-xs text-zinc-400 hover:text-zinc-200"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={newProjBusy || !newProjName.trim()}
                  className="rounded-lg bg-zinc-100 px-3.5 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white disabled:opacity-50"
                >
                  {newProjBusy ? "Creating..." : "Create Project"}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {pairModalOpen && (
        <PairDeviceModal
          transport={transport}
          onClose={() => setPairModalOpen(false)}
        />
      )}

      {searchOpen && (
        <QuickJumpModal
          transport={transport}
          projects={projects}
          activeProjectId={activeProjectId}
          activeTab={activeTab}
          insightsCount={insightsCount}
          onClose={() => setSearchOpen(false)}
          onSelectProject={(pid) => selectProject(pid)}
          onSelectTab={(tab) => {
            setInstanceSettingsOpen(false);
            setActiveTab(tab);
          }}
          onOpenInstanceSettings={() => openInstanceSettings("credentials")}
          onSelectHit={(hit) => {
            setInstanceSettingsOpen(false);
            handleSelectSearchHit(hit);
          }}
        />
      )}
    </div>
    </ThreadReadContext.Provider>
    </ArtifactLinkContext.Provider>
    </QuestionLinkContext.Provider>
  );
}
export default App;
