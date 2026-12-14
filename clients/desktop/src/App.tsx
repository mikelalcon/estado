import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { Menu, Terminal } from "lucide-react";
import {
  addServer,
  forgetProject,
  getProjectView,
  listServers,
  notifyUrgentQuestion,
  onProjectChanged,
  onServerUpdate,
  onTrayRefresh,
  refreshAll,
  removeRemoteServer,
  renameProject,
  replyQuestion,
  sendMessage,
  setMaster,
  setTaskPriority,
} from "./api";
import { CommandPalette } from "./components/CommandPalette";
import { ConnectServerModal } from "./components/ConnectServerModal";
import { DetailDrawer } from "./components/DetailDrawer";
import { PairPhoneModal } from "./components/PairPhoneModal";
import { ProjectBoard } from "./components/ProjectBoard";
import { ServerInbox } from "./components/ServerInbox";
import { SettingsModal } from "./components/SettingsModal";
import { Sidebar } from "./components/Sidebar";
import {
  applySettingsToDocument,
  DEFAULT_SETTINGS,
  FONT_SCALE_ORDER,
  FONT_SCALE_VALUES,
  loadSettings,
  saveSettings,
  shouldNotifyQuestion,
  type AppSettings,
} from "./settings";
import type {
  DrawerSelection,
  ProjectSummary,
  ProjectView,
  ServerSnapshot,
} from "./types";
import { INBOX_PROJECT_ID } from "./types";
import { isEditableTarget } from "./utils";

interface Toast {
  id: number;
  text: string;
  tone: "ok" | "err";
}

export default function App() {
  const [servers, setServers] = useState<ServerSnapshot[]>([]);
  const [selectedServer, setSelectedServer] = useState<string | null>(() =>
    localStorage.getItem("estado.lastServer")
  );
  const [selectedProjectId, setSelectedProjectId] = useState<string | null>(
    () => localStorage.getItem("estado.lastProject")
  );
  const [view, setView] = useState<ProjectView | null>(null);
  const [inboxView, setInboxView] = useState<ProjectView | null>(null);
  const [fetchedAtMs, setFetchedAtMs] = useState<number>(() => Date.now());
  const [nowMs, setNowMs] = useState<number>(() => Date.now());
  const [settings, setSettings] = useState<AppSettings>(() => loadSettings());
  const [loadingView, setLoadingView] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [connectOpen, setConnectOpen] = useState(false);
  const [pairOpen, setPairOpen] = useState(false);
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [sidebarOpen, setSidebarOpen] = useState(false);
  const [drawer, setDrawer] = useState<DrawerSelection>(null);
  const [toast, setToast] = useState<Toast | null>(null);

  const composerRef = useRef<HTMLTextAreaElement | null>(null);
  const settingsRef = useRef<AppSettings>(settings);
  const seenUrgentQuestions = useRef<Set<string>>(new Set());
  const initializedUrgent = useRef(false);
  const pendingDrawerRef = useRef<DrawerSelection>(null);
  const viewReqSeqRef = useRef(0);
  const inboxViewReqSeqRef = useRef(0);
  const serverOnlineRef = useRef<Map<string, boolean>>(new Map());
  const drawerRef = useRef<DrawerSelection>(drawer);
  const selectedRef = useRef<{ server: string | null; project: string | null }>(
    { server: null, project: null }
  );

  settingsRef.current = settings;
  drawerRef.current = drawer;
  selectedRef.current = { server: selectedServer, project: selectedProjectId };

  // Apply font scale & theme CSS variables and persist whenever settings change
  useEffect(() => {
    applySettingsToDocument(settings);
    saveSettings(settings);
  }, [settings]);

  const updateSettings = useCallback((patch: Partial<AppSettings>) => {
    setSettings((prev) => ({ ...prev, ...patch }));
  }, []);

  const cycleTaskFilter = useCallback(() => {
    setSettings((prev) => {
      const next =
        prev.taskFilter === "all"
          ? "pending"
          : prev.taskFilter === "pending"
            ? "active"
            : "all";
      return { ...prev, taskFilter: next };
    });
  }, []);

  const resetSettings = useCallback(() => {
    setSettings(DEFAULT_SETTINGS);
  }, []);

  // Tick every 30s for live task expected-duration & relative-age display
  useEffect(() => {
    const id = setInterval(() => setNowMs(Date.now()), 30_000);
    return () => clearInterval(id);
  }, []);

  const pushToast = useCallback((text: string, tone: "ok" | "err" = "ok") => {
    const id = Date.now();
    setToast({ id, text, tone });
    setTimeout(() => {
      setToast((cur) => (cur?.id === id ? null : cur));
    }, 3200);
  }, []);

  const checkUrgentInSnapshot = useCallback((snap: ServerSnapshot) => {
    const level = settingsRef.current.notifyLevel;
    for (const p of snap.projects) {
      if (!p.questions) continue;
      for (const q of p.questions) {
        if (shouldNotifyQuestion(q.priority, level)) {
          const key = `${snap.name}:${p.id}:${q.q}`;
          if (!seenUrgentQuestions.current.has(key)) {
            seenUrgentQuestions.current.add(key);
            if (initializedUrgent.current) {
              void notifyUrgentQuestion(
                p.name,
                q.q,
                q.priority ?? 2,
                q.text
              );
            }
          }
        }
      }
    }
    initializedUrgent.current = true;
  }, []);

  const loadView = useCallback(
    async (server: string, projectId: string, silent = false) => {
      if (projectId === INBOX_PROJECT_ID) return;
      const seq = ++viewReqSeqRef.current;
      if (!silent) setLoadingView(true);
      try {
        const next = await getProjectView(server, projectId);
        const level = settingsRef.current.notifyLevel;
        for (const q of next.questions) {
          if (shouldNotifyQuestion(q.priority, level)) {
            const key = `${server}:${projectId}:${q.q}`;
            if (!seenUrgentQuestions.current.has(key)) {
              seenUrgentQuestions.current.add(key);
              if (initializedUrgent.current) {
                void notifyUrgentQuestion(
                  next.name,
                  q.q,
                  q.priority ?? 2,
                  q.text
                );
              }
            }
          }
        }
        initializedUrgent.current = true;
        if (
          seq === viewReqSeqRef.current &&
          selectedRef.current.server === server &&
          selectedRef.current.project === projectId
        ) {
          setView(next);
          setFetchedAtMs(Date.now());
          if (pendingDrawerRef.current) {
            setDrawer(pendingDrawerRef.current);
            pendingDrawerRef.current = null;
          }
        }
      } catch (err) {
        if (!silent && seq === viewReqSeqRef.current) {
          pushToast(String(err), "err");
        }
      } finally {
        if (!silent && seq === viewReqSeqRef.current) {
          setLoadingView(false);
        }
      }
    },
    [pushToast]
  );

  const loadInboxView = useCallback(async (server: string, projectId: string) => {
    const seq = ++inboxViewReqSeqRef.current;
    try {
      const next = await getProjectView(server, projectId);
      const curDrawer = drawerRef.current;
      if (
        seq === inboxViewReqSeqRef.current &&
        selectedRef.current.server === server &&
        curDrawer?.kind === "inbox_question" &&
        curDrawer.projectId === projectId
      ) {
        setInboxView(next);
      }
    } catch {
      // Fall back silently to summary question card when view fetch fails.
    }
  }, []);

  // Auto-select saved or first available project when none is selected or saved disappeared
  const pickDefaultProject = useCallback((list: ServerSnapshot[]) => {
    const curSrv = selectedRef.current.server;
    const curProj = selectedRef.current.project;
    if (curSrv && curProj) {
      const srv = list.find((s) => s.name === curSrv);
      if (
        !srv ||
        !srv.online ||
        curProj === INBOX_PROJECT_ID ||
        srv.projects.some((p) => p.id === curProj)
      ) {
        return;
      }
    }
    for (const s of list) {
      if (s.online && s.projects.length > 0) {
        const first = s.projects.find((p) => !p.missing) ?? s.projects[0];
        setSelectedServer(s.name);
        setSelectedProjectId(first.id);
        return;
      }
    }
  }, []);

  // Initial load + live SSE event subscriptions
  useEffect(() => {
    let active = true;
    const unlisteners: Array<() => void> = [];

    listServers()
      .then((list) => {
        if (!active) return;
        for (const snap of list) {
          serverOnlineRef.current.set(snap.name, snap.online);
          checkUrgentInSnapshot(snap);
        }
        setServers(list);
        pickDefaultProject(list);
      })
      .catch(() => {});

    onServerUpdate((snap) => {
      if (!active) return;
      const wasOnline = serverOnlineRef.current.get(snap.name);
      serverOnlineRef.current.set(snap.name, snap.online);
      checkUrgentInSnapshot(snap);
      setServers((prev) => {
        const idx = prev.findIndex((s) => s.name === snap.name);
        return idx >= 0
          ? prev.map((s, i) => (i === idx ? snap : s))
          : [...prev, snap];
      });
      if (
        wasOnline === false &&
        snap.online &&
        selectedRef.current.server === snap.name
      ) {
        const curProj = selectedRef.current.project;
        if (curProj && curProj !== INBOX_PROJECT_ID) {
          void loadView(snap.name, curProj, true);
        }
        const curDrawer = drawerRef.current;
        if (curDrawer?.kind === "inbox_question") {
          void loadInboxView(snap.name, curDrawer.projectId);
        }
      }
    })
      .then((fn) => {
        if (!active) fn();
        else unlisteners.push(fn);
      })
      .catch(() => {});

    onProjectChanged((ev) => {
      if (!active) return;
      if (selectedRef.current.server !== ev.server) return;
      const curProj = selectedRef.current.project;
      if (
        curProj &&
        curProj !== INBOX_PROJECT_ID &&
        (ev.project_id === "*" || curProj === ev.project_id)
      ) {
        void loadView(ev.server, curProj, true);
      }
      const curDrawer = drawerRef.current;
      if (
        curDrawer?.kind === "inbox_question" &&
        (ev.project_id === "*" || curDrawer.projectId === ev.project_id)
      ) {
        void loadInboxView(ev.server, curDrawer.projectId);
      }
    })
      .then((fn) => {
        if (!active) fn();
        else unlisteners.push(fn);
      })
      .catch(() => {});

    return () => {
      active = false;
      for (const fn of unlisteners) fn();
    };
  }, [checkUrgentInSnapshot, loadInboxView, loadView, pickDefaultProject]);

  // Keep selected project valid when server snapshots arrive/update (outside setState updater).
  useEffect(() => {
    if (servers.length > 0) {
      pickDefaultProject(servers);
    }
  }, [servers, pickDefaultProject]);

  // Fetch view and persist selection whenever selected project changes
  useEffect(() => {
    if (!selectedServer || !selectedProjectId) return;
    localStorage.setItem("estado.lastServer", selectedServer);
    localStorage.setItem("estado.lastProject", selectedProjectId);
    if (!pendingDrawerRef.current) {
      setDrawer(null);
    }
    if (selectedProjectId === INBOX_PROJECT_ID) {
      viewReqSeqRef.current += 1;
      setLoadingView(false);
      setView(null);
      return;
    }
    void loadView(selectedServer, selectedProjectId);
  }, [selectedServer, selectedProjectId, loadView]);

  // Fetch full project view on demand when inspecting a ServerInbox question
  useEffect(() => {
    if (drawer?.kind === "inbox_question" && selectedServer) {
      setInboxView((cur) => (cur?.id === drawer.projectId ? cur : null));
      void loadInboxView(selectedServer, drawer.projectId);
    } else {
      inboxViewReqSeqRef.current += 1;
      setInboxView(null);
    }
  }, [drawer, selectedServer, loadInboxView]);

  const handleRefresh = useCallback(async () => {
    setRefreshing(true);
    try {
      const list = await refreshAll();
      for (const snap of list) {
        serverOnlineRef.current.set(snap.name, snap.online);
        checkUrgentInSnapshot(snap);
      }
      setServers(list);
      pickDefaultProject(list);
      if (
        selectedRef.current.server &&
        selectedRef.current.project &&
        selectedRef.current.project !== INBOX_PROJECT_ID
      ) {
        await loadView(
          selectedRef.current.server,
          selectedRef.current.project,
          true
        );
      }
      if (
        selectedRef.current.server &&
        drawerRef.current?.kind === "inbox_question"
      ) {
        await loadInboxView(
          selectedRef.current.server,
          drawerRef.current.projectId
        );
      }
    } catch (err) {
      pushToast(String(err), "err");
    } finally {
      setRefreshing(false);
    }
  }, [checkUrgentInSnapshot, loadInboxView, loadView, pickDefaultProject, pushToast]);

  // Tray "Refresh all servers" menu item
  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | undefined;
    onTrayRefresh(() => {
      void handleRefresh();
    })
      .then((fn) => {
        if (!active) fn();
        else unlisten = fn;
      })
      .catch(() => {});
    return () => {
      active = false;
      unlisten?.();
    };
  }, [handleRefresh]);

  // Global keyboard shortcuts (⌘K, ⌘,, ⌘+/-/0, m, h, r, Esc)
  useEffect(() => {
    const stepFont = (delta: number) => {
      const cur = settingsRef.current.fontScale;
      const idx = FONT_SCALE_ORDER.indexOf(cur);
      const next =
        FONT_SCALE_ORDER[
          Math.max(0, Math.min(FONT_SCALE_ORDER.length - 1, idx + delta))
        ];
      if (next !== cur) {
        updateSettings({ fontScale: next });
        pushToast(`Font size ${Math.round(FONT_SCALE_VALUES[next] * 100)}%`);
      }
    };

    const onKey = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        setPaletteOpen((v) => !v);
        return;
      }
      if ((e.metaKey || e.ctrlKey) && e.key === ",") {
        e.preventDefault();
        setSettingsOpen((v) => !v);
        return;
      }
      if ((e.metaKey || e.ctrlKey) && (e.key === "=" || e.key === "+")) {
        e.preventDefault();
        stepFont(1);
        return;
      }
      if ((e.metaKey || e.ctrlKey) && e.key === "-") {
        e.preventDefault();
        stepFont(-1);
        return;
      }
      if ((e.metaKey || e.ctrlKey) && e.key === "0") {
        e.preventDefault();
        updateSettings({ fontScale: "md" });
        pushToast("Font size 100%");
        return;
      }
      if (e.key === "Escape") {
        if (paletteOpen) setPaletteOpen(false);
        else if (settingsOpen) setSettingsOpen(false);
        else if (pairOpen) setPairOpen(false);
        else if (connectOpen) setConnectOpen(false);
        else if (sidebarOpen) setSidebarOpen(false);
        else if (drawer) setDrawer(null);
        return;
      }
      if (isEditableTarget(e.target)) {
        return;
      }
      if (
        e.metaKey ||
        e.ctrlKey ||
        e.altKey ||
        drawer ||
        connectOpen ||
        pairOpen ||
        settingsOpen ||
        paletteOpen
      ) {
        return;
      }
      if (e.key === "m") {
        e.preventDefault();
        composerRef.current?.focus();
      } else if (e.key === "h") {
        e.preventDefault();
        cycleTaskFilter();
      } else if (e.key === "r") {
        e.preventDefault();
        void handleRefresh();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [
    connectOpen,
    pairOpen,
    settingsOpen,
    sidebarOpen,
    drawer,
    paletteOpen,
    handleRefresh,
    updateSettings,
    cycleTaskFilter,
    pushToast,
  ]);

  const handleReplyQuestion = async (
    q: string,
    how: "ask" | "accept" | "reject" | "option",
    n?: number,
    projectIdOverride?: string
  ) => {
    const targetProject = projectIdOverride ?? selectedProjectId;
    if (!selectedServer || !targetProject || targetProject === INBOX_PROJECT_ID)
      return;
    try {
      await replyQuestion(selectedServer, targetProject, q, how, n);
      pushToast(
        how === "ask"
          ? `Sent ${q} back to agent chat`
          : `Sent reply (${how}) for ${q}`
      );
      if (selectedProjectId === INBOX_PROJECT_ID) {
        const [list] = await Promise.all([
          refreshAll(),
          loadInboxView(selectedServer, targetProject),
        ]);
        setServers(list);
      } else {
        await loadView(selectedServer, targetProject, true);
      }
    } catch (err) {
      pushToast(String(err), "err");
    }
  };

  const handleSendMessage = async (
    text: string,
    target?: string | null,
    projectIdOverride?: string,
    to?: string | null,
    idempotencyKey?: string
  ) => {
    const targetProject = projectIdOverride ?? selectedProjectId;
    if (!selectedServer || !targetProject || targetProject === INBOX_PROJECT_ID)
      return;
    try {
      const res = await sendMessage(
        selectedServer,
        targetProject,
        text,
        target,
        to,
        idempotencyKey
      );
      const toSuffix = to ? ` to @${to.replace(/^@/, "")}` : "";
      pushToast(
        res.m
          ? target
            ? `Sent ${res.m} on ${target}${toSuffix}`
            : `Message ${res.m} sent${toSuffix}`
          : `Message sent${toSuffix}`
      );
      if (selectedProjectId === INBOX_PROJECT_ID) {
        const [list] = await Promise.all([
          refreshAll(),
          loadInboxView(selectedServer, targetProject),
        ]);
        setServers(list);
      } else {
        await loadView(selectedServer, targetProject, true);
      }
    } catch (err) {
      pushToast(String(err), "err");
      throw err;
    }
  };

  const handleSetMaster = async (handle: string, note?: string | null) => {
    if (
      !selectedServer ||
      !selectedProjectId ||
      selectedProjectId === INBOX_PROJECT_ID
    )
      return;
    try {
      await setMaster(selectedServer, selectedProjectId, handle, note);
      await loadView(selectedServer, selectedProjectId, true);
      pushToast(`Master set to @${handle.replace(/^@/, "")}`);
    } catch (err) {
      pushToast(String(err), "err");
      throw err;
    }
  };

  const handleSetTaskPriority = async (taskId: string, priority: number) => {
    if (
      !selectedServer ||
      !selectedProjectId ||
      selectedProjectId === INBOX_PROJECT_ID
    )
      return;
    try {
      await setTaskPriority(selectedServer, selectedProjectId, taskId, priority);
      await loadView(selectedServer, selectedProjectId, true);
      pushToast(`Task ${taskId} priority set to P${priority}`);
    } catch (err) {
      pushToast(String(err), "err");
      throw err;
    }
  };

  const handleRenameProject = async (name: string) => {
    if (
      !selectedServer ||
      !selectedProjectId ||
      selectedProjectId === INBOX_PROJECT_ID
    )
      return;
    try {
      const list = await renameProject(selectedServer, selectedProjectId, name);
      setServers(list);
      await loadView(selectedServer, selectedProjectId, true);
      pushToast(`Renamed project to "${name.trim()}"`);
    } catch (err) {
      pushToast(String(err), "err");
      throw err;
    }
  };

  const handleCopyResume = useCallback(
    (cmd: string, agent: string) => {
      navigator.clipboard
        .writeText(cmd)
        .then(() => pushToast(`Copied ${agent} resume command`))
        .catch(() => pushToast("Failed to copy to clipboard", "err"));
    },
    [pushToast]
  );

  const handleAddServer = async (pairUrl: string, customName?: string) => {
    const snap = await addServer(pairUrl, customName);
    setServers((prev) => {
      const idx = prev.findIndex((s) => s.name === snap.name);
      return idx >= 0
        ? prev.map((s, i) => (i === idx ? snap : s))
        : [...prev, snap];
    });
    if (snap.projects.length > 0) {
      setSelectedServer(snap.name);
      setSelectedProjectId(snap.projects[0].id);
    }
    pushToast(`Connected to ${snap.name}`);
  };

  const handleRemoveServer = async (name: string) => {
    try {
      const list = await removeRemoteServer(name);
      setServers(list);
      if (selectedServer === name) {
        setSelectedServer(null);
        setSelectedProjectId(null);
        setView(null);
        pickDefaultProject(list);
      }
      pushToast(`Removed ${name}`);
    } catch (err) {
      pushToast(String(err), "err");
    }
  };

  const handleForgetProject = async (
    server: string,
    projectId: string,
    projectName: string
  ) => {
    try {
      const list = await forgetProject(server, projectId);
      setServers(list);
      if (selectedServer === server && selectedProjectId === projectId) {
        setSelectedProjectId(null);
        setView(null);
        setDrawer(null);
        pickDefaultProject(list);
      }
      pushToast(`Removed ${projectName} from list`);
    } catch (err) {
      pushToast(String(err), "err");
    }
  };

  const handleCleanMissing = async (
    server: string,
    missing: ProjectSummary[]
  ) => {
    try {
      let list: ServerSnapshot[] | null = null;
      for (const p of missing) {
        list = await forgetProject(server, p.id);
      }
      if (list) {
        setServers(list);
        if (
          selectedServer === server &&
          missing.some((p) => p.id === selectedProjectId)
        ) {
          setSelectedProjectId(null);
          setView(null);
          setDrawer(null);
          pickDefaultProject(list);
        }
      }
      pushToast(
        `Cleaned ${missing.length} missing project${missing.length === 1 ? "" : "s"}`
      );
    } catch (err) {
      pushToast(String(err), "err");
    }
  };

  const handlePaletteSelect = useCallback(
    (srv: string, pid: string, nextDrawer?: DrawerSelection) => {
      if (srv === selectedServer && pid === selectedProjectId) {
        setDrawer(nextDrawer ?? null);
        return;
      }
      pendingDrawerRef.current = nextDrawer ?? null;
      setSelectedServer(srv);
      setSelectedProjectId(pid);
    },
    [selectedServer, selectedProjectId]
  );

  const activeServerSnap = useMemo(
    () => servers.find((s) => s.name === selectedServer) ?? null,
    [servers, selectedServer]
  );

  const inboxDrawerQuestion = useMemo(() => {
    if (drawer?.kind !== "inbox_question") return null;
    const proj = activeServerSnap?.projects.find(
      (p) => p.id === drawer.projectId
    );
    const matchingView =
      inboxView && inboxView.id === drawer.projectId ? inboxView : null;
    const fromView = matchingView
      ? [
          ...matchingView.questions,
          ...(matchingView.resolved_questions ?? []),
        ].find((item) => item.q === drawer.q)
      : undefined;
    const fromSummary = proj?.questions?.find((item) => item.q === drawer.q);
    const q = fromView ?? fromSummary;
    if (!q) return null;
    return {
      projectId: drawer.projectId,
      projectName: matchingView?.name ?? proj?.name ?? drawer.projectName,
      question: q,
    };
  }, [drawer, activeServerSnap, inboxView]);

  return (
    <div className="flex h-full w-full overflow-hidden bg-zinc-950 text-zinc-100">
      {/* Desktop persistent sidebar */}
      <div className="hidden h-full md:flex">
        <Sidebar
          servers={servers}
          selectedServer={selectedServer}
          selectedProjectId={selectedProjectId}
          refreshing={refreshing}
          timeFormat={settings.timeFormat}
          projectOrder={settings.projectOrder}
          onChangeProjectOrder={(projectOrder) =>
            updateSettings({ projectOrder })
          }
          onSelect={(srv, pid) => {
            setSelectedServer(srv);
            setSelectedProjectId(pid);
          }}
          onOpenPalette={() => setPaletteOpen(true)}
          onOpenConnect={() => setConnectOpen(true)}
          onOpenPairPhone={() => setPairOpen(true)}
          onOpenSettings={() => setSettingsOpen(true)}
          onRemoveServer={(name) => void handleRemoveServer(name)}
          onForgetProject={(srv, pid, pname) =>
            void handleForgetProject(srv, pid, pname)
          }
          onCleanMissing={(srv, missing) =>
            void handleCleanMissing(srv, missing)
          }
          onRefresh={() => void handleRefresh()}
        />
      </div>

      {/* Mobile slide-over sidebar (< md) */}
      {sidebarOpen && (
        <div
          className="fixed inset-0 z-40 flex bg-black/60 backdrop-blur-[1px] md:hidden"
          onClick={() => setSidebarOpen(false)}
        >
          <div className="h-full" onClick={(e) => e.stopPropagation()}>
            <Sidebar
              servers={servers}
              selectedServer={selectedServer}
              selectedProjectId={selectedProjectId}
              refreshing={refreshing}
              timeFormat={settings.timeFormat}
              projectOrder={settings.projectOrder}
              onChangeProjectOrder={(projectOrder) =>
                updateSettings({ projectOrder })
              }
              onSelect={(srv, pid) => {
                setSelectedServer(srv);
                setSelectedProjectId(pid);
                setSidebarOpen(false);
              }}
              onOpenPalette={() => {
                setSidebarOpen(false);
                setPaletteOpen(true);
              }}
              onOpenConnect={() => {
                setSidebarOpen(false);
                setConnectOpen(true);
              }}
              onOpenPairPhone={() => {
                setSidebarOpen(false);
                setPairOpen(true);
              }}
              onOpenSettings={() => {
                setSidebarOpen(false);
                setSettingsOpen(true);
              }}
              onRemoveServer={(name) => void handleRemoveServer(name)}
              onForgetProject={(srv, pid, pname) =>
                void handleForgetProject(srv, pid, pname)
              }
              onCleanMissing={(srv, missing) =>
                void handleCleanMissing(srv, missing)
              }
              onRefresh={() => void handleRefresh()}
              onCloseMobile={() => setSidebarOpen(false)}
            />
          </div>
        </div>
      )}

      {selectedProjectId === INBOX_PROJECT_ID && activeServerSnap ? (
        <ServerInbox
          server={activeServerSnap}
          refreshing={refreshing}
          onOpenSidebar={() => setSidebarOpen(true)}
          onRefresh={() => void handleRefresh()}
          onJumpToProject={(pid) => setSelectedProjectId(pid)}
          onOpenDrawer={setDrawer}
          onReplyInboxQuestion={(pid, q, how, n) =>
            handleReplyQuestion(q, how, n, pid)
          }
        />
      ) : view && selectedServer ? (
        <ProjectBoard
          serverName={selectedServer}
          view={view}
          fetchedAtMs={fetchedAtMs}
          nowMs={nowMs}
          loading={loadingView}
          keyboardDisabled={
            !!drawer || connectOpen || pairOpen || settingsOpen || paletteOpen
          }
          settings={settings}
          composerInputRef={composerRef}
          onOpenSidebar={() => setSidebarOpen(true)}
          onUpdateSettings={updateSettings}
          onCycleTaskFilter={cycleTaskFilter}
          onRefresh={() => void handleRefresh()}
          onCopyResume={handleCopyResume}
          onOpenDrawer={setDrawer}
          onQuickReply={(q, how, n) => handleReplyQuestion(q, how, n)}
          onSendMessage={handleSendMessage}
          onSetMaster={handleSetMaster}
          onRenameProject={handleRenameProject}
          onVoiceError={(msg) => pushToast(msg, "err")}
        />
      ) : (
        <main className="relative flex flex-1 flex-col items-center justify-center p-6 text-center">
          <button
            onClick={() => setSidebarOpen(true)}
            aria-label="Open servers menu"
            className="absolute top-3 left-3 rounded border border-zinc-800 bg-zinc-900 p-1.5 text-zinc-300 hover:bg-zinc-800 md:hidden"
          >
            <Menu className="h-4 w-4" />
          </button>
          <div className="max-w-md rounded-2xl border border-zinc-800/80 bg-zinc-900/50 p-6">
            <div className="mx-auto mb-3 flex h-10 w-10 items-center justify-center rounded-xl bg-zinc-800 text-sky-400">
              <Terminal className="h-5 w-5" />
            </div>
            <h2 className="text-sm font-semibold text-zinc-100">
              Waiting for an estado server
            </h2>
            <p className="mt-2 text-xs leading-relaxed text-zinc-400">
              Start the local server on this machine or connect a remote server
              over LAN / Tailscale:
            </p>
            <pre className="mt-3 rounded-lg bg-zinc-950 p-3 text-left font-mono text-[11px] text-zinc-300 ring-1 ring-zinc-800">
              estado install --server{"\n"}estado serve start
            </pre>
            <div className="mt-4 flex items-center justify-center gap-2">
              <button
                onClick={() => void handleRefresh()}
                className="rounded-lg bg-zinc-800 px-3 py-1.5 text-xs font-medium text-zinc-200 hover:bg-zinc-700"
              >
                Retry local
              </button>
              <button
                onClick={() => setConnectOpen(true)}
                className="rounded-lg bg-sky-500 px-3 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-sky-400"
              >
                Connect remote server
              </button>
            </div>
          </div>
        </main>
      )}

      {(view || inboxDrawerQuestion || inboxView) && (
        <DetailDrawer
          view={view}
          inboxView={inboxView}
          inboxQuestion={inboxDrawerQuestion}
          fetchedAtMs={fetchedAtMs}
          nowMs={nowMs}
          settings={settings}
          selection={drawer}
          onClose={() => setDrawer(null)}
          onSelect={setDrawer}
          onJumpToProject={(pid) => setSelectedProjectId(pid)}
          onReplyQuestion={handleReplyQuestion}
          onSendMessage={handleSendMessage}
          onSetTaskPriority={handleSetTaskPriority}
          onVoiceError={(msg) => pushToast(msg, "err")}
        />
      )}

      <CommandPalette
        open={paletteOpen}
        servers={servers}
        selectedServer={selectedServer}
        view={view}
        onClose={() => setPaletteOpen(false)}
        onOpenSettings={() => setSettingsOpen(true)}
        onSelectTarget={handlePaletteSelect}
      />

      <SettingsModal
        open={settingsOpen}
        settings={settings}
        onChange={updateSettings}
        onReset={() => {
          resetSettings();
          pushToast("Settings reset to defaults");
        }}
        onClose={() => setSettingsOpen(false)}
      />

      <ConnectServerModal
        open={connectOpen}
        onClose={() => setConnectOpen(false)}
        onConnect={handleAddServer}
      />

      <PairPhoneModal
        open={pairOpen}
        onClose={() => setPairOpen(false)}
        onToast={pushToast}
      />

      {toast && (
        <div
          className={`fixed right-5 bottom-5 z-50 rounded-lg border px-3.5 py-2 text-xs font-medium shadow-xl ${
            toast.tone === "err"
              ? "border-rose-500/40 bg-rose-950/95 text-rose-200"
              : "border-emerald-500/35 bg-zinc-900/95 text-emerald-200"
          }`}
        >
          {toast.text}
        </div>
      )}
    </div>
  );
}
