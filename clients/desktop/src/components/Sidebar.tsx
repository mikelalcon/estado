import { useMemo, useState } from "react";
import {
  AlertCircle,
  Command,
  HelpCircle,
  Inbox,
  Laptop,
  Plus,
  QrCode,
  RefreshCw,
  Search,
  Server,
  Settings,
  Trash2,
  WifiOff,
  X,
} from "lucide-react";
import type { ProjectSortOrder, TimeFormat } from "../settings";
import type { ProjectSummary, ServerSnapshot } from "../types";
import { INBOX_PROJECT_ID } from "../types";
import { formatTimestamp, presenceMeta } from "../utils";

interface SidebarProps {
  servers: ServerSnapshot[];
  selectedServer: string | null;
  selectedProjectId: string | null;
  refreshing: boolean;
  timeFormat: TimeFormat;
  projectOrder: ProjectSortOrder;
  onChangeProjectOrder: (order: ProjectSortOrder) => void;
  onSelect: (server: string, projectId: string) => void;
  onOpenPalette: () => void;
  onOpenConnect: () => void;
  onOpenPairPhone: () => void;
  onOpenSettings: () => void;
  onRemoveServer: (name: string) => void;
  onForgetProject: (
    server: string,
    projectId: string,
    projectName: string
  ) => void;
  onCleanMissing: (server: string, missing: ProjectSummary[]) => void;
  onRefresh: () => void;
  onCloseMobile?: () => void;
}

export function Sidebar({
  servers,
  selectedServer,
  selectedProjectId,
  refreshing,
  timeFormat,
  projectOrder,
  onChangeProjectOrder,
  onSelect,
  onOpenPalette,
  onOpenConnect,
  onOpenPairPhone,
  onOpenSettings,
  onRemoveServer,
  onForgetProject,
  onCleanMissing,
  onRefresh,
  onCloseMobile,
}: SidebarProps) {
  const [query, setQuery] = useState("");
  const [onlyWaiting, setOnlyWaiting] = useState(false);
  const [confirmForget, setConfirmForget] = useState<string | null>(null);

  const totalOpenQuestions = useMemo(
    () =>
      servers.reduce(
        (acc, s) =>
          acc + s.projects.reduce((pAcc, p) => pAcc + p.open_questions, 0),
        0
      ),
    [servers]
  );

  const filterProject = (p: ProjectSummary) => {
    if (onlyWaiting && p.open_questions === 0 && p.stalled === 0) return false;
    if (!query.trim()) return true;
    const q = query.toLowerCase();
    return (
      p.name.toLowerCase().includes(q) ||
      (p.about?.toLowerCase().includes(q) ?? false) ||
      p.path.toLowerCase().includes(q)
    );
  };

  return (
    <aside className="flex h-full w-72 shrink-0 flex-col border-r border-zinc-800/80 bg-zinc-950 md:w-60 md:bg-zinc-950/90">
      {/* Top brand + actions */}
      <div className="flex items-center justify-between border-b border-zinc-800/80 px-3 py-2 pt-[max(0.5rem,env(safe-area-inset-top))]">
        <div className="flex items-center gap-1.5">
          <div className="flex h-5 w-5 items-center justify-center rounded bg-gradient-to-br from-emerald-500/20 via-sky-500/20 to-amber-500/20 ring-1 ring-zinc-700/80">
            <div className="flex flex-col gap-0.5">
              <span className="block h-0.5 w-2.5 rounded-full bg-emerald-400" />
              <span className="block h-0.5 w-2 rounded-full bg-sky-400" />
              <span className="block h-0.5 w-1.5 rounded-full bg-amber-400" />
            </div>
          </div>
          <span className="text-xs font-semibold tracking-tight text-zinc-100">
            estado
          </span>
          {totalOpenQuestions > 0 && (
            <span className="rounded-full bg-amber-500/15 px-1.5 py-0.2 font-mono text-[10px] font-medium text-amber-300 ring-1 ring-amber-500/30">
              {totalOpenQuestions}Q
            </span>
          )}
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={onOpenPalette}
            title="Quick switch (⌘K)"
            className="inline-flex items-center gap-0.5 rounded border border-zinc-800 bg-zinc-900 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400 transition hover:border-zinc-700 hover:text-zinc-100"
          >
            <Command className="h-2.5 w-2.5" />
            <span>K</span>
          </button>
          <button
            onClick={onRefresh}
            title="Refresh all servers (r)"
            className="rounded p-1 text-zinc-400 transition hover:bg-zinc-800/80 hover:text-zinc-100"
          >
            <RefreshCw
              className={`h-3 w-3 ${refreshing ? "animate-spin text-sky-400" : ""}`}
            />
          </button>
          <button
            onClick={onOpenConnect}
            title="Connect remote estado server"
            className="flex items-center gap-1 rounded bg-zinc-800/90 px-1.5 py-0.5 text-[11px] font-medium text-zinc-200 ring-1 ring-zinc-700/80 transition hover:bg-zinc-700/90 hover:text-white"
          >
            <Plus className="h-3 w-3" />
            <span>Server</span>
          </button>
          {onCloseMobile && (
            <button
              onClick={onCloseMobile}
              aria-label="Close sidebar"
              className="rounded p-1 text-zinc-400 transition hover:bg-zinc-800 hover:text-zinc-100 md:hidden"
            >
              <X className="h-4 w-4" />
            </button>
          )}
        </div>
      </div>

      {/* Search & waiting filter */}
      <div className="space-y-1.5 border-b border-zinc-800/60 px-2.5 py-2">
        <div className="relative">
          <Search className="pointer-events-none absolute top-1/2 left-2 h-3 w-3 -translate-y-1/2 text-zinc-500" />
          <input
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Filter projects..."
            className="w-full rounded border border-zinc-800 bg-zinc-900/90 py-1 pr-2 pl-6.5 text-[11px] text-zinc-100 placeholder-zinc-500 outline-none transition focus:border-sky-500/60"
          />
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={() => setOnlyWaiting(false)}
            className={`flex-1 rounded px-1.5 py-0.5 text-[10px] font-medium transition ${
              !onlyWaiting
                ? "bg-zinc-800 text-zinc-100"
                : "text-zinc-400 hover:text-zinc-200"
            }`}
          >
            All
          </button>
          <button
            onClick={() => setOnlyWaiting(true)}
            className={`flex-1 rounded px-1.5 py-0.5 text-[10px] font-medium transition ${
              onlyWaiting
                ? "bg-amber-500/20 text-amber-200 ring-1 ring-amber-500/30"
                : "text-zinc-400 hover:text-zinc-200"
            }`}
          >
            Attention
          </button>
          <button
            type="button"
            onClick={() =>
              onChangeProjectOrder(
                projectOrder === "recent" ? "questions" : "recent"
              )
            }
            title={
              projectOrder === "recent"
                ? "Sorted by latest activity — click for questions first"
                : "Sorted by open questions first — click for latest activity"
            }
            className={`rounded border px-1.5 py-0.5 text-[10px] font-medium transition ${
              projectOrder === "recent"
                ? "border-sky-500/35 bg-sky-500/15 text-sky-300"
                : "border-zinc-800 bg-zinc-900 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
            }`}
          >
            {projectOrder === "recent" ? "Recent" : "Q first"}
          </button>
        </div>
      </div>

      {/* Grouped server & project list */}
      <div className="flex-1 overflow-y-auto px-1.5 py-2">
        {servers.map((srv) => {
          const filtered = srv.projects.filter(filterProject);
          const visible =
            projectOrder === "recent"
              ? [...filtered].sort((a, b) => {
                  if (a.missing !== b.missing) return a.missing ? 1 : -1;
                  const ta = a.last ? Date.parse(a.last) || 0 : 0;
                  const tb = b.last ? Date.parse(b.last) || 0 : 0;
                  if (ta !== tb) return tb - ta;
                  return a.name.localeCompare(b.name);
                })
              : filtered;
          const missingProjects = srv.projects.filter((p) => p.missing);
          const serverOpenQ = srv.projects.reduce(
            (n, p) => n + p.open_questions,
            0
          );
          const hasUrgent = srv.projects.some((p) =>
            (p.questions ?? []).some(
              (q) => q.priority !== null && q.priority <= 1
            )
          );
          const inboxSelected =
            selectedServer === srv.name &&
            selectedProjectId === INBOX_PROJECT_ID;

          return (
            <div key={srv.name} className="mb-3 last:mb-0">
              <div className="mb-1 flex items-center justify-between px-1.5">
                <div className="flex min-w-0 items-center gap-1.5">
                  {srv.is_local ? (
                    <Laptop className="h-3 w-3 shrink-0 text-zinc-500" />
                  ) : (
                    <Server className="h-3 w-3 shrink-0 text-zinc-500" />
                  )}
                  <span className="truncate text-[10px] font-semibold tracking-wider text-zinc-400 uppercase">
                    {srv.name}
                  </span>
                  <span
                    className={`h-1.5 w-1.5 shrink-0 rounded-full ${
                      srv.online ? "bg-emerald-400" : "bg-zinc-600"
                    }`}
                    title={srv.online ? `Online (${srv.addr ?? ""})` : "Offline"}
                  />
                </div>
                {srv.is_local ? (
                  <button
                    onClick={onOpenPairPhone}
                    title="Pair a phone or remote client (QR)"
                    className="rounded p-0.5 text-zinc-500 transition hover:bg-zinc-800 hover:text-sky-400"
                  >
                    <QrCode className="h-3 w-3" />
                  </button>
                ) : (
                  <button
                    onClick={() => onRemoveServer(srv.name)}
                    title={`Disconnect ${srv.name}`}
                    className="rounded p-0.5 text-zinc-500 transition hover:bg-zinc-800 hover:text-rose-400"
                  >
                    <Trash2 className="h-3 w-3" />
                  </button>
                )}
              </div>

              {!srv.online ? (
                <div className="mx-1 rounded-md border border-zinc-800/80 bg-zinc-900/50 p-2 text-[10px] text-zinc-400">
                  <div className="flex items-center gap-1.5 font-medium text-zinc-300">
                    <WifiOff className="h-3 w-3 text-zinc-500" />
                    <span>
                      {srv.is_local ? "Local server offline" : "Unreachable"}
                    </span>
                  </div>
                  {srv.is_local ? (
                    <p className="mt-1 leading-relaxed text-zinc-500">
                      Run{" "}
                      <code className="rounded bg-zinc-800 px-1 py-0.5 text-[10px] text-zinc-300">
                        estado serve
                      </code>{" "}
                      or{" "}
                      <code className="rounded bg-zinc-800 px-1 py-0.5 text-[10px] text-zinc-300">
                        estado serve start
                      </code>
                    </p>
                  ) : (
                    <p
                      className="mt-1 truncate text-zinc-500"
                      title={srv.error ?? ""}
                    >
                      {srv.error ?? "Waiting to reconnect..."}
                    </p>
                  )}
                </div>
              ) : (
                <div className="space-y-0.5">
                  {/* Per-server Inbox row */}
                  <button
                    onClick={() => onSelect(srv.name, INBOX_PROJECT_ID)}
                    className={`flex w-full items-center justify-between gap-1.5 rounded-md border px-2 py-1 text-left text-[11px] font-medium transition ${
                      inboxSelected
                        ? "border-amber-500/45 bg-amber-500/15 text-amber-100"
                        : "border-transparent text-zinc-400 hover:border-zinc-800/80 hover:bg-zinc-900/80 hover:text-zinc-200"
                    }`}
                  >
                    <span className="flex items-center gap-1.5">
                      <Inbox
                        className={`h-3 w-3 ${
                          hasUrgent
                            ? "text-rose-400"
                            : serverOpenQ > 0
                              ? "text-amber-400"
                              : "text-zinc-500"
                        }`}
                      />
                      <span>Inbox</span>
                    </span>
                    {serverOpenQ > 0 ? (
                      <span
                        className={`rounded px-1.5 py-0.2 font-mono text-[10px] font-semibold ${
                          hasUrgent
                            ? "bg-rose-500/20 text-rose-300 ring-1 ring-rose-500/35"
                            : "bg-amber-500/20 text-amber-300"
                        }`}
                      >
                        {serverOpenQ}
                      </span>
                    ) : (
                      <span className="font-mono text-[10px] text-zinc-600">
                        0
                      </span>
                    )}
                  </button>

                  {missingProjects.length > 0 && (
                    <button
                      type="button"
                      onClick={() => onCleanMissing(srv.name, missingProjects)}
                      title="Remove missing projects from the server's registry (no files deleted)"
                      className="flex w-full items-center justify-between gap-1.5 rounded-md border border-rose-500/25 bg-rose-500/10 px-2 py-1 text-left text-[10px] font-medium text-rose-300 transition hover:bg-rose-500/20"
                    >
                      <span className="flex items-center gap-1.5">
                        <Trash2 className="h-3 w-3 shrink-0" />
                        <span>
                          Clean {missingProjects.length} missing project
                          {missingProjects.length === 1 ? "" : "s"}
                        </span>
                      </span>
                      <span className="font-mono text-[9px] uppercase">
                        Clean
                      </span>
                    </button>
                  )}

                  {visible.length === 0 ? (
                    <div className="px-2 py-1.5 text-[11px] text-zinc-500">
                      {srv.projects.length === 0
                        ? "No projects registered"
                        : "No matches"}
                    </div>
                  ) : (
                    visible.map((p) => {
                      const selected =
                        selectedServer === srv.name &&
                        selectedProjectId === p.id;
                      const pct =
                        p.total > 0 ? Math.round((p.done / p.total) * 100) : 0;
                      const pres = presenceMeta(p.presence);
                      const rowKey = `${srv.name}:${p.id}`;
                      const confirming = confirmForget === rowKey;
                      return (
                        <div
                          key={p.id}
                          role="button"
                          tabIndex={0}
                          onClick={() => onSelect(srv.name, p.id)}
                          onKeyDown={(e) => {
                            if (e.key === "Enter" || e.key === " ") {
                              e.preventDefault();
                              onSelect(srv.name, p.id);
                            }
                          }}
                          className={`group w-full cursor-pointer rounded-md border px-2 py-1.5 text-left transition ${
                            selected
                              ? "border-sky-500/40 bg-sky-500/10 text-zinc-100"
                              : "border-transparent bg-transparent text-zinc-300 hover:border-zinc-800/80 hover:bg-zinc-900/80"
                          }`}
                        >
                          <div className="flex items-center justify-between gap-1.5">
                            <div className="flex min-w-0 items-center gap-1.5">
                              <span
                                className={`h-1.5 w-1.5 shrink-0 rounded-full ${
                                  p.missing ? "bg-rose-400" : pres.dot
                                }`}
                                title={
                                  p.missing
                                    ? `Missing folder: ${p.path}`
                                    : pres.label
                                }
                              />
                              <span
                                className={`truncate text-xs font-medium ${
                                  p.missing ? "text-zinc-400 line-through" : ""
                                }`}
                              >
                                {p.name}
                              </span>
                            </div>
                            <div
                              className="flex shrink-0 items-center gap-1"
                              onClick={(e) => e.stopPropagation()}
                            >
                              {p.open_questions > 0 && !p.missing && (
                                <span className="flex items-center gap-0.5 rounded bg-amber-500/20 px-1 py-0.2 font-mono text-[10px] font-semibold text-amber-300">
                                  <HelpCircle className="h-2.5 w-2.5" />
                                  {p.open_questions}
                                </span>
                              )}
                              {p.missing ? (
                                <button
                                  type="button"
                                  onClick={() =>
                                    onForgetProject(srv.name, p.id, p.name)
                                  }
                                  title={`Forget missing project (${p.path})`}
                                  className="inline-flex items-center gap-0.5 rounded bg-rose-500/15 px-1.5 py-0.5 text-[10px] font-medium text-rose-300 transition hover:bg-rose-500/30"
                                >
                                  <AlertCircle className="h-2.5 w-2.5" />
                                  <span>Forget</span>
                                </button>
                              ) : confirming ? (
                                <button
                                  type="button"
                                  onClick={() => {
                                    setConfirmForget(null);
                                    onForgetProject(srv.name, p.id, p.name);
                                  }}
                                  onBlur={() => setConfirmForget(null)}
                                  title="Click again to unregister from viewer (log files stay on disk)"
                                  className="rounded bg-rose-500/20 px-1.5 py-0.5 text-[10px] font-medium text-rose-300 transition hover:bg-rose-500/30"
                                >
                                  Hide?
                                </button>
                              ) : (
                                <button
                                  type="button"
                                  onClick={() => {
                                    setConfirmForget(rowKey);
                                    setTimeout(
                                      () =>
                                        setConfirmForget((cur) =>
                                          cur === rowKey ? null : cur
                                        ),
                                      3500
                                    );
                                  }}
                                  title="Remove from project list (log files untouched)"
                                  className="rounded p-0.5 text-zinc-500 opacity-0 transition group-hover:opacity-100 hover:bg-zinc-800 hover:text-rose-400 focus:opacity-100"
                                >
                                  <X className="h-3 w-3" />
                                </button>
                              )}
                            </div>
                          </div>

                          {p.missing ? (
                            <p
                              className="mt-0.5 truncate font-mono text-[10px] leading-tight text-zinc-500"
                              title={p.path}
                            >
                              missing · {p.path}
                            </p>
                          ) : (
                            <>
                              {p.about && (
                                <p className="mt-0.5 truncate text-[10px] leading-tight text-zinc-500">
                                  {p.about}
                                </p>
                              )}

                              <div className="mt-1 flex items-center gap-1.5">
                                <div className="h-1 flex-1 overflow-hidden rounded-full bg-zinc-800">
                                  <div
                                    className={`h-full rounded-full transition-all ${
                                      pct === 100
                                        ? "bg-emerald-400"
                                        : p.stalled > 0
                                          ? "bg-amber-400"
                                          : "bg-sky-400"
                                    }`}
                                    style={{ width: `${pct}%` }}
                                  />
                                </div>
                                <span className="font-mono text-[10px] text-zinc-500">
                                  {p.done}/{p.total}
                                </span>
                                {p.last && (
                                  <span className="text-[10px] text-zinc-600">
                                    {formatTimestamp(p.last, timeFormat)}
                                  </span>
                                )}
                              </div>
                            </>
                          )}
                        </div>
                      );
                    })
                  )}
                </div>
              )}
            </div>
          );
        })}
      </div>

      {/* Footer shortcuts + settings */}
      <div className="flex items-center justify-between border-t border-zinc-800/80 px-2.5 py-1.5 pb-[max(0.375rem,env(safe-area-inset-bottom))] text-[10px] text-zinc-500">
        <div className="flex items-center gap-2">
          <span>
            <kbd className="rounded bg-zinc-800 px-1 py-0.2 font-mono text-zinc-300">
              j/k
            </kbd>{" "}
            nav
          </span>
          <span>
            <kbd className="rounded bg-zinc-800 px-1 py-0.2 font-mono text-zinc-300">
              m
            </kbd>{" "}
            msg
          </span>
          <span>
            <kbd className="rounded bg-zinc-800 px-1 py-0.2 font-mono text-zinc-300">
              h
            </kbd>{" "}
            hide
          </span>
        </div>
        <button
          onClick={onOpenSettings}
          title="Settings (⌘,)"
          className="inline-flex items-center gap-1 rounded px-1.5 py-0.5 text-[10px] font-medium text-zinc-400 transition hover:bg-zinc-800 hover:text-zinc-100"
        >
          <Settings className="h-3 w-3" />
          <span>Settings</span>
        </button>
      </div>
    </aside>
  );
}
