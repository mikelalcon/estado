import { useMemo, useState } from "react";
import {
  AlertCircle,
  HelpCircle,
  Laptop,
  Plus,
  RefreshCw,
  Search,
  Server,
  Trash2,
  WifiOff,
} from "lucide-react";
import type { ProjectSummary, ServerSnapshot } from "../types";
import { formatAgo, presenceMeta } from "../utils";

interface SidebarProps {
  servers: ServerSnapshot[];
  selectedServer: string | null;
  selectedProjectId: string | null;
  refreshing: boolean;
  onSelect: (server: string, projectId: string) => void;
  onOpenConnect: () => void;
  onRemoveServer: (name: string) => void;
  onRefresh: () => void;
}

export function Sidebar({
  servers,
  selectedServer,
  selectedProjectId,
  refreshing,
  onSelect,
  onOpenConnect,
  onRemoveServer,
  onRefresh,
}: SidebarProps) {
  const [query, setQuery] = useState("");
  const [onlyWaiting, setOnlyWaiting] = useState(false);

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
    <aside className="flex h-full w-72 shrink-0 flex-col border-r border-zinc-800/80 bg-zinc-950/90">
      {/* Top brand + actions */}
      <div className="flex items-center justify-between border-b border-zinc-800/80 px-3.5 py-3">
        <div className="flex items-center gap-2">
          <div className="flex h-6 w-6 items-center justify-center rounded-md bg-gradient-to-br from-emerald-500/20 via-sky-500/20 to-amber-500/20 ring-1 ring-zinc-700/80">
            <div className="flex flex-col gap-0.5">
              <span className="block h-0.5 w-3 rounded-full bg-emerald-400" />
              <span className="block h-0.5 w-2.5 rounded-full bg-sky-400" />
              <span className="block h-0.5 w-2 rounded-full bg-amber-400" />
            </div>
          </div>
          <span className="text-sm font-semibold tracking-tight text-zinc-100">
            estado
          </span>
          {totalOpenQuestions > 0 && (
            <span className="rounded-full bg-amber-500/15 px-1.5 py-0.5 font-mono text-[11px] font-medium text-amber-300 ring-1 ring-amber-500/30">
              {totalOpenQuestions} Q
            </span>
          )}
        </div>
        <div className="flex items-center gap-1">
          <button
            onClick={onRefresh}
            title="Refresh all servers (r)"
            className="rounded-md p-1.5 text-zinc-400 transition hover:bg-zinc-800/80 hover:text-zinc-100"
          >
            <RefreshCw
              className={`h-3.5 w-3.5 ${refreshing ? "animate-spin text-sky-400" : ""}`}
            />
          </button>
          <button
            onClick={onOpenConnect}
            title="Connect remote estado server"
            className="flex items-center gap-1 rounded-md bg-zinc-800/90 px-2 py-1 text-xs font-medium text-zinc-200 ring-1 ring-zinc-700/80 transition hover:bg-zinc-700/90 hover:text-white"
          >
            <Plus className="h-3.5 w-3.5" />
            <span>Server</span>
          </button>
        </div>
      </div>

      {/* Search & waiting filter */}
      <div className="space-y-2 border-b border-zinc-800/60 px-3 py-2.5">
        <div className="relative">
          <Search className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-zinc-500" />
          <input
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Filter projects..."
            className="w-full rounded-md border border-zinc-800 bg-zinc-900/90 py-1.5 pr-2.5 pl-8 text-xs text-zinc-100 placeholder-zinc-500 outline-none transition focus:border-sky-500/60 focus:ring-1 focus:ring-sky-500/30"
          />
        </div>
        <div className="flex items-center gap-1.5">
          <button
            onClick={() => setOnlyWaiting(false)}
            className={`flex-1 rounded px-2 py-1 text-[11px] font-medium transition ${
              !onlyWaiting
                ? "bg-zinc-800 text-zinc-100"
                : "text-zinc-400 hover:text-zinc-200"
            }`}
          >
            All projects
          </button>
          <button
            onClick={() => setOnlyWaiting(true)}
            className={`flex-1 rounded px-2 py-1 text-[11px] font-medium transition ${
              onlyWaiting
                ? "bg-amber-500/20 text-amber-200 ring-1 ring-amber-500/30"
                : "text-zinc-400 hover:text-zinc-200"
            }`}
          >
            Needs attention
          </button>
        </div>
      </div>

      {/* Grouped server & project list */}
      <div className="flex-1 overflow-y-auto px-2 py-2.5">
        {servers.map((srv) => {
          const visible = srv.projects.filter(filterProject);
          return (
            <div key={srv.name} className="mb-4 last:mb-0">
              <div className="mb-1 flex items-center justify-between px-2">
                <div className="flex min-w-0 items-center gap-1.5">
                  {srv.is_local ? (
                    <Laptop className="h-3.5 w-3.5 shrink-0 text-zinc-400" />
                  ) : (
                    <Server className="h-3.5 w-3.5 shrink-0 text-zinc-400" />
                  )}
                  <span className="truncate text-[11px] font-semibold tracking-wider text-zinc-400 uppercase">
                    {srv.name}
                  </span>
                  <span
                    className={`h-1.5 w-1.5 shrink-0 rounded-full ${
                      srv.online ? "bg-emerald-400" : "bg-zinc-600"
                    }`}
                    title={srv.online ? `Online (${srv.addr ?? ""})` : "Offline"}
                  />
                </div>
                {!srv.is_local && (
                  <button
                    onClick={() => onRemoveServer(srv.name)}
                    title={`Disconnect ${srv.name}`}
                    className="rounded p-1 text-zinc-500 transition hover:bg-zinc-800 hover:text-rose-400"
                  >
                    <Trash2 className="h-3 w-3" />
                  </button>
                )}
              </div>

              {!srv.online ? (
                <div className="mx-1 rounded-lg border border-zinc-800/80 bg-zinc-900/50 p-2.5 text-[11px] text-zinc-400">
                  <div className="flex items-center gap-1.5 font-medium text-zinc-300">
                    <WifiOff className="h-3.5 w-3.5 text-zinc-500" />
                    <span>{srv.is_local ? "Local server offline" : "Unreachable"}</span>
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
                    <p className="mt-1 truncate text-zinc-500" title={srv.error ?? ""}>
                      {srv.error ?? "Waiting to reconnect..."}
                    </p>
                  )}
                </div>
              ) : visible.length === 0 ? (
                <div className="px-2.5 py-2 text-xs text-zinc-500">
                  {srv.projects.length === 0
                    ? "No projects registered yet"
                    : "No matching projects"}
                </div>
              ) : (
                <div className="space-y-1">
                  {visible.map((p) => {
                    const selected =
                      selectedServer === srv.name && selectedProjectId === p.id;
                    const pct =
                      p.total > 0 ? Math.round((p.done / p.total) * 100) : 0;
                    const pres = presenceMeta(p.presence);
                    return (
                      <button
                        key={p.id}
                        onClick={() => onSelect(srv.name, p.id)}
                        className={`group w-full rounded-lg border px-2.5 py-2 text-left transition ${
                          selected
                            ? "border-sky-500/40 bg-sky-500/10 text-zinc-100"
                            : "border-transparent bg-transparent text-zinc-300 hover:border-zinc-800 hover:bg-zinc-900/80"
                        }`}
                      >
                        <div className="flex items-center justify-between gap-2">
                          <div className="flex min-w-0 items-center gap-1.5">
                            <span
                              className={`h-2 w-2 shrink-0 rounded-full ${pres.dot}`}
                              title={pres.label}
                            />
                            <span className="truncate text-[13px] font-medium">
                              {p.name}
                            </span>
                          </div>
                          <div className="flex shrink-0 items-center gap-1">
                            {p.open_questions > 0 && (
                              <span className="flex items-center gap-0.5 rounded-full bg-amber-500/20 px-1.5 py-0.5 font-mono text-[10px] font-semibold text-amber-300">
                                <HelpCircle className="h-2.5 w-2.5" />
                                {p.open_questions}
                              </span>
                            )}
                            {p.missing && (
                              <AlertCircle className="h-3.5 w-3.5 text-rose-400" />
                            )}
                          </div>
                        </div>

                        {p.about && (
                          <p className="mt-0.5 truncate text-[11px] text-zinc-500">
                            {p.about}
                          </p>
                        )}

                        <div className="mt-2 flex items-center gap-2">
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
                              {formatAgo(p.last)}
                            </span>
                          )}
                        </div>
                      </button>
                    );
                  })}
                </div>
              )}
            </div>
          );
        })}
      </div>

      {/* Footer shortcuts hint */}
      <div className="flex items-center justify-between border-t border-zinc-800/80 px-3 py-2 text-[10px] text-zinc-500">
        <span>
          <kbd className="rounded bg-zinc-800 px-1 py-0.5 font-mono text-zinc-300">
            m
          </kbd>{" "}
          message
        </span>
        <span>
          <kbd className="rounded bg-zinc-800 px-1 py-0.5 font-mono text-zinc-300">
            h
          </kbd>{" "}
          pending
        </span>
        <span>
          <kbd className="rounded bg-zinc-800 px-1 py-0.5 font-mono text-zinc-300">
            r
          </kbd>{" "}
          refresh
        </span>
      </div>
    </aside>
  );
}
