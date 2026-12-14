import { useEffect, useMemo, useRef, useState } from "react";
import {
  Folder,
  HelpCircle,
  Inbox,
  ListTodo,
  Scale,
  Search,
  Settings,
} from "lucide-react";
import type {
  DrawerSelection,
  ProjectView,
  ServerSnapshot,
} from "../types";
import { INBOX_PROJECT_ID } from "../types";

interface CommandPaletteProps {
  open: boolean;
  servers: ServerSnapshot[];
  selectedServer: string | null;
  view: ProjectView | null;
  onClose: () => void;
  onOpenSettings: () => void;
  onSelectTarget: (
    server: string,
    projectId: string,
    drawer?: DrawerSelection
  ) => void;
}

interface PaletteItem {
  key: string;
  kind: "inbox" | "project" | "question" | "task" | "decision" | "action";
  title: string;
  subtitle: string;
  badge?: string;
  searchText: string;
  action: () => void;
}

export function CommandPalette({
  open,
  servers,
  selectedServer,
  view,
  onClose,
  onOpenSettings,
  onSelectTarget,
}: CommandPaletteProps) {
  const [query, setQuery] = useState("");
  const [activeIdx, setActiveIdx] = useState(0);
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (open) {
      setQuery("");
      setActiveIdx(0);
      setTimeout(() => inputRef.current?.focus(), 20);
    }
  }, [open]);

  const allItems = useMemo<PaletteItem[]>(() => {
    const list: PaletteItem[] = [];

    // 1. Per-server Inboxes
    for (const srv of servers) {
      if (!srv.online) continue;
      const openQ = srv.projects.reduce((n, p) => n + p.open_questions, 0);
      list.push({
        key: `inbox:${srv.name}`,
        kind: "inbox",
        title: `${srv.name} · Server Inbox`,
        subtitle:
          openQ > 0
            ? `${openQ} open question${openQ === 1 ? "" : "s"} across ${srv.projects.length} projects`
            : `All caught up across ${srv.projects.length} projects`,
        badge: openQ > 0 ? `${openQ}Q` : undefined,
        searchText: `inbox questions ${srv.name}`.toLowerCase(),
        action: () => onSelectTarget(srv.name, INBOX_PROJECT_ID, null),
      });
    }

    // 2. All projects across servers
    for (const srv of servers) {
      if (!srv.online) continue;
      for (const p of srv.projects) {
        list.push({
          key: `proj:${srv.name}:${p.id}`,
          kind: "project",
          title: p.name,
          subtitle: `${srv.name}${p.about ? ` · ${p.about}` : ""}`,
          badge: `${p.done}/${p.total}`,
          searchText: `${srv.name} ${p.name} ${p.about ?? ""} ${p.path}`.toLowerCase(),
          action: () => onSelectTarget(srv.name, p.id, null),
        });
      }
    }

    // 3. Current project's questions (open + resolved), tasks, and decisions
    if (view && selectedServer) {
      for (const q of [...view.questions, ...(view.resolved_questions ?? [])]) {
        const st = q.state ?? "open";
        const stateLabel =
          st === "open"
            ? "open question"
            : st === "answered"
              ? "answered question"
              : "retired question";
        list.push({
          key: `q:${view.id}:${q.q}`,
          kind: "question",
          title: `${q.q} ${q.text}`,
          subtitle: `${view.name} · ${stateLabel}${q.task ? ` · task ${q.task}` : ""}`,
          badge:
            st === "open"
              ? q.priority !== null
                ? `P${q.priority}`
                : "Q"
              : st,
          searchText: `${q.q} ${q.text} ${q.pick ?? ""} ${q.resolution ?? ""} ${q.task ?? ""} ${st} ${view.name}`.toLowerCase(),
          action: () =>
            onSelectTarget(selectedServer, view.id, {
              kind: "question",
              q: q.q,
            }),
        });
      }
      for (const t of [...view.tasks].reverse()) {
        const prioBadge =
          t.priority !== null && t.priority !== undefined
            ? `P${t.priority}`
            : undefined;
        list.push({
          key: `t:${view.id}:${t.id}`,
          kind: "task",
          title: `${t.id} ${t.title}`,
          subtitle: `${view.name} · ${t.status.replace("_", " ")}${t.msg ? ` · ${t.msg}` : ""}`,
          badge: prioBadge ?? (t.pct !== null ? `${t.pct}%` : undefined),
          searchText: `${t.id} ${prioBadge ?? ""} ${t.title} ${t.status} ${t.msg ?? ""} ${view.name}`.toLowerCase(),
          action: () =>
            onSelectTarget(selectedServer, view.id, { kind: "task", id: t.id }),
        });
      }
      for (const d of [...view.decisions].reverse()) {
        list.push({
          key: `d:${view.id}:${d.d}`,
          kind: "decision",
          title: `${d.d} ${d.text}`,
          subtitle: `${view.name} · decision${d.task ? ` · task ${d.task}` : ""}`,
          searchText: `${d.d} ${d.text} ${d.task ?? ""} ${view.name}`.toLowerCase(),
          action: () =>
            onSelectTarget(selectedServer, view.id, {
              kind: "decision",
              d: d.d,
            }),
        });
      }
    }

    // 4. App actions
    list.push({
      key: "action:settings",
      kind: "action",
      title: "Open Settings",
      subtitle: "Font size, theme, density, notifications, duration thresholds, shortcuts",
      badge: "⌘,",
      searchText:
        "settings preferences font size theme dark light high contrast density notifications composer shortcuts",
      action: onOpenSettings,
    });

    return list;
  }, [servers, selectedServer, view, onSelectTarget, onOpenSettings]);

  const filtered = useMemo(() => {
    const terms = query.trim().toLowerCase().split(/\s+/).filter(Boolean);
    if (terms.length === 0) return allItems.slice(0, 30);
    return allItems
      .filter((item) => terms.every((t) => item.searchText.includes(t)))
      .slice(0, 30);
  }, [allItems, query]);

  useEffect(() => {
    setActiveIdx(0);
  }, [query]);

  if (!open) return null;

  const choose = (item: PaletteItem | undefined) => {
    if (!item) return;
    item.action();
    onClose();
  };

  const iconFor = (kind: PaletteItem["kind"]) => {
    switch (kind) {
      case "inbox":
        return <Inbox className="h-3.5 w-3.5 text-amber-400" />;
      case "project":
        return <Folder className="h-3.5 w-3.5 text-sky-400" />;
      case "question":
        return <HelpCircle className="h-3.5 w-3.5 text-amber-300" />;
      case "task":
        return <ListTodo className="h-3.5 w-3.5 text-zinc-400" />;
      case "decision":
        return <Scale className="h-3.5 w-3.5 text-violet-400" />;
      case "action":
        return <Settings className="h-3.5 w-3.5 text-sky-400" />;
    }
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/60 pt-[12vh] backdrop-blur-[1px]"
      onClick={onClose}
    >
      <div
        className="w-full max-w-xl overflow-hidden rounded-xl border border-zinc-800 bg-zinc-900 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
      >
        <div className="flex items-center gap-2.5 border-b border-zinc-800 px-3.5 py-2.5">
          <Search className="h-4 w-4 shrink-0 text-zinc-500" />
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onKeyDown={(e) => {
              if (e.key === "ArrowDown" || (e.ctrlKey && e.key === "n")) {
                e.preventDefault();
                setActiveIdx((i) =>
                  filtered.length === 0 ? 0 : (i + 1) % filtered.length
                );
              } else if (e.key === "ArrowUp" || (e.ctrlKey && e.key === "p")) {
                e.preventDefault();
                setActiveIdx((i) =>
                  filtered.length === 0
                    ? 0
                    : (i - 1 + filtered.length) % filtered.length
                );
              } else if (e.key === "Enter") {
                e.preventDefault();
                choose(filtered[activeIdx]);
              } else if (e.key === "Escape") {
                e.preventDefault();
                onClose();
              }
            }}
            placeholder="Jump to server inbox, project, task, question, or decision..."
            className="flex-1 bg-transparent text-xs text-zinc-100 placeholder-zinc-500 outline-none"
          />
          <kbd className="rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
            ESC
          </kbd>
        </div>

        <div className="max-h-[55vh] overflow-y-auto p-1.5">
          {filtered.length === 0 ? (
            <div className="py-8 text-center text-xs text-zinc-500">
              No matches for &ldquo;{query}&rdquo;
            </div>
          ) : (
            filtered.map((item, idx) => (
              <button
                key={item.key}
                onMouseEnter={() => setActiveIdx(idx)}
                onClick={() => choose(item)}
                className={`flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left transition ${
                  idx === activeIdx
                    ? "bg-sky-500/15 text-zinc-100 ring-1 ring-sky-500/35"
                    : "text-zinc-300 hover:bg-zinc-800/70"
                }`}
              >
                <div className="flex min-w-0 items-center gap-2.5">
                  <span className="shrink-0">{iconFor(item.kind)}</span>
                  <div className="min-w-0">
                    <div className="truncate text-xs font-medium">
                      {item.title}
                    </div>
                    <div className="truncate text-[10px] text-zinc-500">
                      {item.subtitle}
                    </div>
                  </div>
                </div>
                {item.badge && (
                  <span className="shrink-0 rounded bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300">
                    {item.badge}
                  </span>
                )}
              </button>
            ))
          )}
        </div>

        <div className="flex items-center justify-between border-t border-zinc-800/80 px-3.5 py-1.5 text-[10px] text-zinc-500">
          <span>↑↓ navigate · Enter jump</span>
          <span>⌘K quick switch</span>
        </div>
      </div>
    </div>
  );
}
