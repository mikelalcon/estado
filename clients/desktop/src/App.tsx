import { useCallback, useEffect, useRef, useState } from "react";
import { Terminal } from "lucide-react";
import {
  addServer,
  getProjectView,
  listServers,
  notifyUrgentQuestion,
  onProjectChanged,
  onServerUpdate,
  refreshAll,
  removeRemoteServer,
  replyQuestion,
  sendMessage,
} from "./api";
import { ConnectServerModal } from "./components/ConnectServerModal";
import { DetailDrawer } from "./components/DetailDrawer";
import { ProjectBoard } from "./components/ProjectBoard";
import { Sidebar } from "./components/Sidebar";
import type { DrawerSelection, ProjectView, ServerSnapshot } from "./types";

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
  const [loadingView, setLoadingView] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const [hideDone, setHideDone] = useState(false);
  const [connectOpen, setConnectOpen] = useState(false);
  const [drawer, setDrawer] = useState<DrawerSelection>(null);
  const [toast, setToast] = useState<Toast | null>(null);

  const composerRef = useRef<HTMLTextAreaElement | null>(null);
  const seenUrgentQuestions = useRef<Set<string>>(new Set());
  const initializedUrgent = useRef(false);
  const selectedRef = useRef<{ server: string | null; project: string | null }>(
    { server: null, project: null }
  );

  selectedRef.current = { server: selectedServer, project: selectedProjectId };

  const pushToast = useCallback((text: string, tone: "ok" | "err" = "ok") => {
    const id = Date.now();
    setToast({ id, text, tone });
    setTimeout(() => {
      setToast((cur) => (cur?.id === id ? null : cur));
    }, 3200);
  }, []);

  const loadView = useCallback(
    async (server: string, projectId: string, silent = false) => {
      if (!silent) setLoadingView(true);
      try {
        const next = await getProjectView(server, projectId);
        // Check for newly opened P0/P1 questions for OS notifications
        for (const q of next.questions) {
          if (q.priority !== null && q.priority <= 1) {
            const key = `${server}:${projectId}:${q.q}`;
            if (!seenUrgentQuestions.current.has(key)) {
              seenUrgentQuestions.current.add(key);
              if (initializedUrgent.current) {
                void notifyUrgentQuestion(next.name, q.q, q.priority, q.text);
              }
            }
          }
        }
        initializedUrgent.current = true;
        if (
          selectedRef.current.server === server &&
          selectedRef.current.project === projectId
        ) {
          setView(next);
        }
      } catch (err) {
        if (!silent) {
          pushToast(String(err), "err");
        }
      } finally {
        if (!silent) setLoadingView(false);
      }
    },
    [pushToast]
  );

  // Auto-select saved or first available project when none is selected or saved disappeared
  const pickDefaultProject = useCallback((list: ServerSnapshot[]) => {
    const curSrv = selectedRef.current.server;
    const curProj = selectedRef.current.project;
    if (curSrv && curProj) {
      const srv = list.find((s) => s.name === curSrv);
      // Keep current selection while its server is still connecting or still has the project.
      if (!srv || !srv.online || srv.projects.some((p) => p.id === curProj)) {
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
        setServers(list);
        pickDefaultProject(list);
      })
      .catch(() => {});

    onServerUpdate((snap) => {
      if (!active) return;
      setServers((prev) => {
        const idx = prev.findIndex((s) => s.name === snap.name);
        const next =
          idx >= 0
            ? prev.map((s, i) => (i === idx ? snap : s))
            : [...prev, snap];
        pickDefaultProject(next);
        return next;
      });
    })
      .then((fn) => unlisteners.push(fn))
      .catch(() => {});

    onProjectChanged((ev) => {
      if (!active) return;
      if (
        selectedRef.current.server === ev.server &&
        selectedRef.current.project === ev.project_id
      ) {
        void loadView(ev.server, ev.project_id, true);
      } else {
        // Still inspect background projects for urgent P0/P1 notifications
        getProjectView(ev.server, ev.project_id)
          .then((pv) => {
            for (const q of pv.questions) {
              if (q.priority !== null && q.priority <= 1) {
                const key = `${ev.server}:${ev.project_id}:${q.q}`;
                if (!seenUrgentQuestions.current.has(key)) {
                  seenUrgentQuestions.current.add(key);
                  if (initializedUrgent.current) {
                    void notifyUrgentQuestion(pv.name, q.q, q.priority, q.text);
                  }
                }
              }
            }
          })
          .catch(() => {});
      }
    })
      .then((fn) => unlisteners.push(fn))
      .catch(() => {});

    return () => {
      active = false;
      for (const fn of unlisteners) fn();
    };
  }, [loadView, pickDefaultProject]);

  // Fetch view and persist selection whenever selected project changes
  useEffect(() => {
    if (!selectedServer || !selectedProjectId) return;
    localStorage.setItem("estado.lastServer", selectedServer);
    localStorage.setItem("estado.lastProject", selectedProjectId);
    setDrawer(null);
    void loadView(selectedServer, selectedProjectId);
  }, [selectedServer, selectedProjectId, loadView]);

  const handleRefresh = useCallback(async () => {
    setRefreshing(true);
    try {
      const list = await refreshAll();
      setServers(list);
      pickDefaultProject(list);
      if (selectedRef.current.server && selectedRef.current.project) {
        await loadView(
          selectedRef.current.server,
          selectedRef.current.project,
          true
        );
      }
    } catch (err) {
      pushToast(String(err), "err");
    } finally {
      setRefreshing(false);
    }
  }, [loadView, pickDefaultProject, pushToast]);

  // Global keyboard shortcuts (m, h, r, Esc)
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (connectOpen) setConnectOpen(false);
        else if (drawer) setDrawer(null);
        return;
      }
      const target = e.target as HTMLElement | null;
      if (
        target &&
        (target.tagName === "INPUT" || target.tagName === "TEXTAREA")
      ) {
        return;
      }
      if (e.metaKey || e.ctrlKey || e.altKey || drawer || connectOpen) return;
      if (e.key === "m") {
        e.preventDefault();
        composerRef.current?.focus();
      } else if (e.key === "h") {
        e.preventDefault();
        setHideDone((v) => !v);
      } else if (e.key === "r") {
        e.preventDefault();
        void handleRefresh();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [connectOpen, drawer, handleRefresh]);

  const handleReplyQuestion = async (
    q: string,
    how: "ask" | "accept" | "reject" | "option",
    n?: number
  ) => {
    if (!selectedServer || !selectedProjectId) return;
    try {
      await replyQuestion(selectedServer, selectedProjectId, q, how, n);
      pushToast(
        how === "ask"
          ? `Sent ${q} back to agent chat`
          : `Sent reply (${how}) for ${q}`
      );
      await loadView(selectedServer, selectedProjectId, true);
    } catch (err) {
      pushToast(String(err), "err");
    }
  };

  const handleSendMessage = async (text: string) => {
    if (!selectedServer || !selectedProjectId) return;
    try {
      const res = await sendMessage(selectedServer, selectedProjectId, text);
      pushToast(res.m ? `Message ${res.m} sent` : "Message sent");
      await loadView(selectedServer, selectedProjectId, true);
    } catch (err) {
      pushToast(String(err), "err");
      throw err;
    }
  };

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

  return (
    <div className="flex h-full w-full overflow-hidden bg-zinc-950 text-zinc-100">
      <Sidebar
        servers={servers}
        selectedServer={selectedServer}
        selectedProjectId={selectedProjectId}
        refreshing={refreshing}
        onSelect={(srv, pid) => {
          setSelectedServer(srv);
          setSelectedProjectId(pid);
        }}
        onOpenConnect={() => setConnectOpen(true)}
        onRemoveServer={(name) => void handleRemoveServer(name)}
        onRefresh={() => void handleRefresh()}
      />

      {view && selectedServer ? (
        <ProjectBoard
          serverName={selectedServer}
          view={view}
          hideDone={hideDone}
          loading={loadingView}
          composerInputRef={composerRef}
          onToggleHideDone={() => setHideDone((v) => !v)}
          onRefresh={() => void handleRefresh()}
          onOpenDrawer={setDrawer}
          onQuickReply={handleReplyQuestion}
          onSendMessage={handleSendMessage}
        />
      ) : (
        <main className="flex flex-1 flex-col items-center justify-center p-8 text-center">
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

      {view && (
        <DetailDrawer
          view={view}
          selection={drawer}
          onClose={() => setDrawer(null)}
          onSelect={setDrawer}
          onReplyQuestion={handleReplyQuestion}
        />
      )}

      <ConnectServerModal
        open={connectOpen}
        onClose={() => setConnectOpen(false)}
        onConnect={handleAddServer}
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
