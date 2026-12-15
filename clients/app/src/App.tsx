import { useCallback, useEffect, useMemo, useState } from "react";
import {
  BarChart3,
  Bot,
  CloudOff,
  Inbox,
  Kanban,
  LayoutDashboard,
  LogOut,
  MessageSquare,
  OctagonAlert,
  Play,
  QrCode,
  Search,
  Sparkles,
  Terminal,
  Wifi,
} from "lucide-react";
import { AuthScreen } from "./components/AuthScreen";
import { BoardView } from "./components/BoardView";
import { InboxView } from "./components/InboxView";
import { InsightsView } from "./components/InsightsView";
import { OverviewView } from "./components/OverviewView";
import { PairDeviceModal } from "./components/PairDeviceModal";
import { PartyDrawer } from "./components/PartyDrawer";
import { RoomsView } from "./components/RoomsView";
import { SearchModal } from "./components/SearchModal";
import { ServerSwitcher } from "./components/ServerSwitcher";
import { createDemoTransport, createTransport } from "./transport";
import type { ConnectionState, EstadoTransport } from "./transport/types";
import type {
  AgentRosterEntry,
  AuthMeResponse,
  CalmInboxResponse,
  Project,
  ProjectOverviewResponse,
  Question,
  SearchHit,
  Task,
} from "./types/estado";

type TabKey = "inbox" | "overview" | "board" | "rooms" | "insights";

const EMPTY_INBOX: CalmInboxResponse = {
  blocking: [],
  ready_fyi: [],
  background: [],
  counts: { blocking: 0, ready_fyi: 0, background: 0, total: 0 },
};

export function App() {
  const [liveTransport] = useState<EstadoTransport>(() => createTransport());
  const [transport, setTransport] = useState<EstadoTransport>(liveTransport);

  const [auth, setAuth] = useState<AuthMeResponse | null>(null);
  const [booting, setBooting] = useState(true);
  const [authError, setAuthError] = useState<string | null>(null);

  const [projects, setProjects] = useState<Project[]>([]);
  const [activeProjectId, setActiveProjectId] = useState<string | null>(null);
  const [overview, setOverview] = useState<ProjectOverviewResponse | null>(null);
  const [inbox, setInbox] = useState<CalmInboxResponse>(EMPTY_INBOX);
  const [questions, setQuestions] = useState<Question[]>([]);
  const [agents, setAgents] = useState<AgentRosterEntry[]>([]);

  const [activeTab, setActiveTab] = useState<TabKey>("inbox");
  const [selectedTaskId, setSelectedTaskId] = useState<string | null>(null);
  const [focusThreadId, setFocusThreadId] = useState<string | null>(null);

  const [partyOpen, setPartyOpen] = useState(false);
  const [pairModalOpen, setPairModalOpen] = useState(false);
  const [searchOpen, setSearchOpen] = useState(false);
  const [pauseBusy, setPauseBusy] = useState(false);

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

  // Initial auth probe
  const checkAuth = useCallback(
    async (activeTransport: EstadoTransport) => {
      setBooting(true);
      setAuthError(null);
      try {
        const me = await activeTransport.getAuthMe();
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
      try {
        const projList = await transport.listProjects();
        setProjects(projList);
        const targetId =
          projectIdOverride ??
          (activeProjectId && projList.some((p) => p.id === activeProjectId)
            ? activeProjectId
            : projList[0]?.id ?? null);

        if (targetId !== activeProjectId) {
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
          setAgents([]);
          setInbox(await inboxPromise);
          return;
        }

        const [ov, inb, qs, ags] = await Promise.all([
          transport.getProjectOverview(targetId),
          inboxPromise,
          transport.listQuestions(targetId).catch(() => [] as Question[]),
          transport.listAgents(targetId).catch(() => [] as AgentRosterEntry[]),
        ]);
        setOverview(ov);
        setInbox(inb);
        setQuestions(qs);
        setAgents(ags);
      } catch {
        // Keep last cached state on transient failure
      }
    },
    [auth, activeProjectId, transport],
  );

  useEffect(() => {
    if (auth) {
      void refreshWorkspace();
    }
  }, [auth, activeProjectId, transport, refreshWorkspace]);

  // Real-time SSE stream subscription
  useEffect(() => {
    if (!auth) return;
    return transport.subscribeEvents(activeProjectId ?? undefined, (ev) => {
      if (ev.type === "revoked") {
        setAuth(null);
        setAuthError("Your session was revoked. Please sign in again.");
      } else if (ev.type === "inbox_item") {
        void refreshWorkspace();
      }
    });
  }, [auth, activeProjectId, transport, refreshWorkspace]);

  // Global `/` shortcut to open search modal from any view
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      const inInput =
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable);
      if (!inInput && e.key === "/" && activeProjectId) {
        e.preventDefault();
        setSearchOpen(true);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [activeProjectId]);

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

  const awaitingApprovalCount = useMemo(
    () =>
      agents.filter((a) => a.telemetry?.presence_state === "awaiting_approval")
        .length,
    [agents],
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
    } else if (hit.entity_kind === "message") {
      setActiveTab("rooms");
    }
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
      <div className="flex h-full w-full items-center justify-center bg-zinc-950 text-xs text-zinc-500">
        Connecting to Estado...
      </div>
    );
  }

  if (!auth) {
    return (
      <AuthScreen
        transport={transport}
        connectionError={authError}
        onAuthenticated={(me) => setAuth(me)}
        onEnterDemo={handleEnterDemo}
      />
    );
  }

  return (
    <div className="flex h-full w-full flex-col overflow-hidden bg-zinc-950 text-zinc-100">
      {/* TOP NAVIGATION CHROME */}
      <header className="flex h-12 shrink-0 items-center justify-between gap-2 border-b border-zinc-800/90 bg-zinc-950/95 px-3">
        {/* Left: Brand, Multi-Server Switcher (mobile only), Project Selector */}
        <div className="flex min-w-0 items-center gap-2">
          <div className="flex items-center gap-1.5 pr-1">
            <Terminal className="h-4 w-4 text-emerald-400" />
            <span className="hidden text-xs font-semibold tracking-tight text-zinc-100 sm:inline">
              Estado
            </span>
          </div>

          {/* Strictly gated to multi-server mobile shell */}
          {transport.capabilities.multiServer && (
            <ServerSwitcher
              transport={transport}
              onServerChanged={() => void refreshWorkspace()}
            />
          )}

          {projects.length > 0 && (
            <select
              value={activeProjectId ?? ""}
              onChange={(e) => setActiveProjectId(e.target.value)}
              className="max-w-[160px] truncate rounded-md border border-zinc-800 bg-zinc-900/80 px-2 py-1 text-xs font-medium text-zinc-200 focus:border-zinc-700 focus:outline-none"
            >
              {projects.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
          )}
        </div>

        {/* Center: Primary Nav Tabs (Insights strictly hidden when insights_count === 0) */}
        <nav className="flex items-center gap-0.5 rounded-lg border border-zinc-800/80 bg-zinc-900/50 p-0.5">
          <button
            type="button"
            onClick={() => setActiveTab("inbox")}
            className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
              activeTab === "inbox"
                ? "bg-zinc-800 text-zinc-100"
                : "text-zinc-400 hover:text-zinc-200"
            }`}
          >
            <Inbox className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">Inbox</span>
            {inbox.counts.blocking > 0 && (
              <span className="rounded-full bg-rose-500/20 px-1.5 py-0.2 font-mono text-[10px] text-rose-300 tabular-nums">
                {inbox.counts.blocking}
              </span>
            )}
          </button>

          <button
            type="button"
            onClick={() => setActiveTab("overview")}
            className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
              activeTab === "overview"
                ? "bg-zinc-800 text-zinc-100"
                : "text-zinc-400 hover:text-zinc-200"
            }`}
          >
            <LayoutDashboard className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">Overview</span>
          </button>

          <button
            type="button"
            onClick={() => setActiveTab("board")}
            className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
              activeTab === "board"
                ? "bg-zinc-800 text-zinc-100"
                : "text-zinc-400 hover:text-zinc-200"
            }`}
          >
            <Kanban className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">Board</span>
          </button>

          <button
            type="button"
            onClick={() => setActiveTab("rooms")}
            className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
              activeTab === "rooms"
                ? "bg-zinc-800 text-zinc-100"
                : "text-zinc-400 hover:text-zinc-200"
            }`}
          >
            <MessageSquare className="h-3.5 w-3.5" />
            <span className="hidden sm:inline">Rooms</span>
          </button>

          {/* Conditional Insights Tab: strictly hidden when insights_count === 0 */}
          {insightsCount > 0 && (
            <button
              type="button"
              onClick={() => setActiveTab("insights")}
              className={`inline-flex items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition ${
                activeTab === "insights"
                  ? "bg-zinc-800 text-zinc-100"
                  : "text-zinc-400 hover:text-zinc-200"
              }`}
            >
              <BarChart3 className="h-3.5 w-3.5 text-indigo-400" />
              <span className="hidden sm:inline">Insights</span>
              <span className="rounded-full bg-indigo-500/20 px-1.5 py-0.2 font-mono text-[10px] text-indigo-300 tabular-nums">
                {insightsCount}
              </span>
            </button>
          )}
        </nav>

        {/* Right: Emergency Brake, Search, Offline/Outbox, Pair Phone, Party Drawer, User */}
        <div className="flex items-center gap-1.5">
          {/* Emergency Brake Toggle */}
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
              className={`inline-flex items-center gap-1 rounded-md border px-2 py-1 text-[11px] font-medium transition ${
                activeProject.paused
                  ? "border-rose-500/60 bg-rose-500/20 text-rose-200 hover:bg-rose-500/30"
                  : "border-zinc-800 bg-zinc-900 text-zinc-300 hover:border-rose-500/40 hover:text-rose-200"
              }`}
            >
              {activeProject.paused ? (
                <>
                  <Play className="h-3 w-3" />
                  <span className="hidden md:inline">Resume</span>
                </>
              ) : (
                <>
                  <OctagonAlert className="h-3 w-3 text-rose-400" />
                  <span className="hidden md:inline">Pause</span>
                </>
              )}
            </button>
          )}

          {/* Search trigger */}
          {activeProjectId && (
            <button
              type="button"
              onClick={() => setSearchOpen(true)}
              title="Search (/)"
              className="rounded-md border border-zinc-800 bg-zinc-900 p-1.5 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
            >
              <Search className="h-3.5 w-3.5" />
            </button>
          )}

          {/* Connection / Outbox / Demo Indicator */}
          {transport.isDemo ? (
            <button
              type="button"
              onClick={handleExitDemo}
              title="Exit Demo Mode and connect to live server"
              className="inline-flex items-center gap-1 rounded-md border border-indigo-500/30 bg-indigo-500/10 px-2 py-1 text-[10px] font-medium text-indigo-300 hover:bg-indigo-500/20"
            >
              <Sparkles className="h-3 w-3" />
              Demo
            </button>
          ) : connState === "offline" || pendingOutbox > 0 ? (
            <button
              type="button"
              onClick={() => void transport.flushOutbox()}
              title="Offline queue — click to retry flush"
              className="inline-flex items-center gap-1 rounded-md border border-amber-500/40 bg-amber-500/10 px-2 py-1 font-mono text-[10px] text-amber-200"
            >
              <CloudOff className="h-3 w-3" />
              {pendingOutbox > 0 ? `${pendingOutbox} queued` : "offline"}
            </button>
          ) : (
            <span
              title={`SSE ${connState}`}
              className="hidden items-center px-1 text-emerald-400/80 lg:inline-flex"
            >
              <Wifi className="h-3.5 w-3.5" />
            </span>
          )}

          {/* Pair Phone (Web PWA only) */}
          {transport.capabilities.canGeneratePairCode && (
            <button
              type="button"
              onClick={() => setPairModalOpen(true)}
              title="Pair mobile device via 5-minute QR code"
              className="rounded-md border border-zinc-800 bg-zinc-900 p-1.5 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
            >
              <QrCode className="h-3.5 w-3.5" />
            </button>
          )}

          {/* Agents & Party Drawer Toggle */}
          <button
            type="button"
            onClick={() => setPartyOpen((o) => !o)}
            className={`relative inline-flex items-center gap-1.5 rounded-md border px-2 py-1 text-xs transition ${
              partyOpen
                ? "border-zinc-700 bg-zinc-800 text-zinc-100"
                : "border-zinc-800 bg-zinc-900 text-zinc-300 hover:border-zinc-700"
            }`}
          >
            <Bot className="h-3.5 w-3.5 text-emerald-400" />
            <span className="hidden font-mono text-[11px] tabular-nums sm:inline">
              {agents.length}
            </span>
            {awaitingApprovalCount > 0 && (
              <span
                title={`${awaitingApprovalCount} agent awaiting approval`}
                className="h-2 w-2 rounded-full bg-amber-400 animate-approval-pulse"
              />
            )}
          </button>

          {/* User handle & Logout */}
          <button
            type="button"
            onClick={() => void handleLogout()}
            title={`Signed in as @${auth.principal.handle} — Sign out`}
            className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-900 px-2 py-1 font-mono text-[11px] text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
          >
            <span className="hidden lg:inline">@{auth.principal.handle}</span>
            <LogOut className="h-3 w-3" />
          </button>
        </div>
      </header>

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

      {/* ACTIVE VIEWPORT */}
      <main className="min-h-0 flex-1 overflow-y-auto">
        {activeTab === "inbox" && (
          <InboxView
            transport={transport}
            projectId={activeProjectId ?? ""}
            inbox={inbox}
            questions={questions}
            onRefresh={() => refreshWorkspace()}
            onOpenThread={(tid) => {
              setFocusThreadId(tid);
              setActiveTab("rooms");
            }}
            onOpenTask={(tid) => {
              setSelectedTaskId(tid);
              setActiveTab("board");
            }}
          />
        )}

        {activeTab === "overview" && overview && (
          <OverviewView
            transport={transport}
            overview={overview}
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
            agents={agents}
            selectedTaskId={selectedTaskId}
            onSelectTask={setSelectedTaskId}
            onRefresh={() => refreshWorkspace()}
            onOpenSearch={() => setSearchOpen(true)}
            onOpenEntityThread={(t) => void handleOpenEntityThread(t)}
          />
        )}

        {activeTab === "rooms" && activeProjectId && (
          <RoomsView
            transport={transport}
            projectId={activeProjectId}
            currentPrincipal={auth.principal}
            agents={agents}
            initialThreadId={focusThreadId}
            onRefreshProject={() => refreshWorkspace()}
          />
        )}

        {activeTab === "insights" && activeProjectId && insightsCount > 0 && (
          <InsightsView transport={transport} projectId={activeProjectId} />
        )}
      </main>

      {/* OVERLAYS & DRAWERS */}
      {partyOpen && activeProjectId && (
        <PartyDrawer
          transport={transport}
          projectId={activeProjectId}
          agents={agents}
          onClose={() => setPartyOpen(false)}
          onRefresh={() => refreshWorkspace()}
        />
      )}

      {pairModalOpen && (
        <PairDeviceModal
          transport={transport}
          onClose={() => setPairModalOpen(false)}
        />
      )}

      {searchOpen && activeProjectId && (
        <SearchModal
          transport={transport}
          projectId={activeProjectId}
          onClose={() => setSearchOpen(false)}
          onSelectHit={handleSelectSearchHit}
        />
      )}
    </div>
  );
}
export default App;
