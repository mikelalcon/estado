import { useEffect, useMemo, useRef, useState } from "react";
import {
  Activity,
  BarChart3,
  CornerDownLeft,
  FileText,
  FolderGit2,
  Inbox,
  Kanban,
  LayoutDashboard,
  Loader2,
  MessageSquare,
  Scale,
  Search,
  Server,
  Settings,
  X,
} from "lucide-react";
import { useBackHandler } from "../lib/backStack";
import type { AppTabKey } from "../lib/router";
import type { EstadoTransport } from "../transport/types";
import type { Project, SearchHit } from "../types/estado";

export interface QuickJumpModalProps {
  transport: EstadoTransport;
  projects: Project[];
  activeProjectId: string | null;
  activeTab: AppTabKey;
  insightsCount: number;
  onClose: () => void;
  onSelectProject: (projectId: string) => void;
  onSelectTab: (tab: AppTabKey) => void;
  onOpenInstanceSettings?: () => void;
  onSelectHit: (hit: SearchHit) => void;
}

type PaletteItem =
  | {
      id: string;
      group: "view";
      tab: AppTabKey;
      label: string;
      hint: string;
      icon: typeof Kanban;
    }
  | {
      id: string;
      group: "instance_settings";
      label: string;
      hint: string;
      icon: typeof Server;
    }
  | {
      id: string;
      group: "project";
      project: Project;
      label: string;
      hint: string;
    }
  | {
      id: string;
      group: "search";
      hit: SearchHit;
      label: string;
      hint: string;
    };

const VIEW_DEFINITIONS: Array<{
  tab: AppTabKey;
  label: string;
  keywords: string;
  icon: typeof Kanban;
}> = [
  { tab: "board", label: "Board", keywords: "tasks subtasks kanban work", icon: Kanban },
  { tab: "inbox", label: "Needs You", keywords: "inbox questions approvals blocking", icon: Inbox },
  { tab: "overview", label: "Overview", keywords: "milestones epics burnup roadmap", icon: LayoutDashboard },
  { tab: "rooms", label: "Rooms", keywords: "chat threads messages general", icon: MessageSquare },
  { tab: "decisions", label: "Decisions", keywords: "d# adr choices architecture", icon: Scale },
  { tab: "artifacts", label: "Artifacts", keywords: "a# plans reports specs reviews verification diffs markdown docs", icon: FileText },
  { tab: "timeline", label: "Activity", keywords: "timeline events log history", icon: Activity },
  { tab: "insights", label: "Insights", keywords: "analyst performance review", icon: BarChart3 },
  { tab: "settings", label: "Project Settings", keywords: "project harness gates members sync danger delete", icon: Settings },
];

export function QuickJumpModal({
  transport,
  projects,
  activeProjectId,
  activeTab,
  insightsCount,
  onClose,
  onSelectProject,
  onSelectTab,
  onOpenInstanceSettings,
  onSelectHit,
}: QuickJumpModalProps) {
  const [query, setQuery] = useState("");
  const [hits, setHits] = useState<SearchHit[]>([]);
  const [loading, setLoading] = useState(false);
  const [activeIndex, setActiveIndex] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);

  useBackHandler(true, onClose);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  useEffect(() => {
    const trimmed = query.trim();
    if (!trimmed || !activeProjectId) {
      setHits([]);
      setLoading(false);
      return;
    }
    let cancelled = false;
    const timer = setTimeout(() => {
      setLoading(true);
      transport
        .searchProject(activeProjectId, trimmed)
        .then((res) => {
          if (!cancelled) setHits(res);
        })
        .catch(() => {
          if (!cancelled) setHits([]);
        })
        .finally(() => {
          if (!cancelled) setLoading(false);
        });
    }, 150);
    return () => {
      cancelled = true;
      clearTimeout(timer);
    };
  }, [query, activeProjectId, transport]);

  const items = useMemo<PaletteItem[]>(() => {
    const q = query.trim().toLowerCase();
    const out: PaletteItem[] = [];

    // 1. Views / Tabs
    for (const v of VIEW_DEFINITIONS) {
      if (v.tab === "insights" && insightsCount === 0) continue;
      if (
        !q ||
        v.label.toLowerCase().includes(q) ||
        v.tab.toLowerCase().includes(q) ||
        v.keywords.includes(q)
      ) {
        out.push({
          id: `view:${v.tab}`,
          group: "view",
          tab: v.tab,
          label: v.label,
          hint: v.tab === activeTab ? "Current view" : "Switch view",
          icon: v.icon,
        });
      }
    }

    if (
      onOpenInstanceSettings &&
      (!q ||
        "instance account settings tokens credentials invites passkeys linked github linear pair".includes(
          q,
        ))
    ) {
      out.push({
        id: "instance:settings",
        group: "instance_settings",
        label: "Instance & Account Settings",
        hint: "Tokens, linked accounts, invites, passkeys",
        icon: Server,
      });
    }

    // 2. Projects
    for (const p of projects) {
      if (
        !q ||
        p.name.toLowerCase().includes(q) ||
        p.slug.toLowerCase().includes(q)
      ) {
        out.push({
          id: `project:${p.id}`,
          group: "project",
          project: p,
          label: p.name,
          hint: p.id === activeProjectId ? `${p.slug} · active` : p.slug,
        });
      }
    }

    // 3. Live FTS5 search hits
    for (const hit of hits) {
      out.push({
        id: `hit:${hit.entity_kind}:${hit.entity_id}`,
        group: "search",
        hit,
        label: hit.title,
        hint: hit.snippet || hit.entity_kind,
      });
    }

    return out;
  }, [
    query,
    projects,
    activeProjectId,
    activeTab,
    insightsCount,
    hits,
    onOpenInstanceSettings,
  ]);

  useEffect(() => {
    setActiveIndex(0);
  }, [query, hits.length]);

  const clampedIndex =
    items.length > 0 ? Math.min(activeIndex, items.length - 1) : 0;

  const activateItem = (item: PaletteItem | undefined) => {
    if (!item) return;
    if (item.group === "view") {
      onSelectTab(item.tab);
    } else if (item.group === "instance_settings") {
      onOpenInstanceSettings?.();
    } else if (item.group === "project") {
      onSelectProject(item.project.id);
    } else {
      onSelectHit(item.hit);
    }
    onClose();
  };

  const handleKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      if (items.length > 0) {
        setActiveIndex((prev) => (prev + 1) % items.length);
      }
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      if (items.length > 0) {
        setActiveIndex((prev) => (prev - 1 + items.length) % items.length);
      }
    } else if (e.key === "Enter") {
      e.preventDefault();
      activateItem(items[clampedIndex]);
    } else if (e.key === "Escape") {
      e.preventDefault();
      onClose();
    }
  };

  const renderGroupHeader = (label: string) => (
    <div className="bg-zinc-950/90 px-3.5 py-1.5 text-[10px] font-medium uppercase tracking-wider text-zinc-500">
      {label}
    </div>
  );

  let lastGroup: PaletteItem["group"] | null = null;

  return (
    <div
      className="fixed inset-0 z-50 flex items-start justify-center bg-black/70 px-3 pt-12 backdrop-blur-xs sm:pt-20"
      onClick={onClose}
    >
      <div
        className="w-full max-w-xl overflow-hidden rounded-xl border border-zinc-800 bg-zinc-950 shadow-2xl"
        onClick={(e) => e.stopPropagation()}
        onKeyDown={handleKeyDown}
      >
        {/* Input Row */}
        <div className="flex items-center gap-2.5 border-b border-zinc-800 px-3.5 py-2.5">
          {loading ? (
            <Loader2 className="h-4 w-4 shrink-0 animate-spin text-emerald-400" />
          ) : (
            <Search className="h-4 w-4 shrink-0 text-zinc-500" />
          )}
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Jump to project, view, task, Q#, D#, A#, or message..."
            className="w-full bg-transparent text-sm text-zinc-100 placeholder-zinc-500 focus:outline-none sm:text-xs"
          />
          <button
            type="button"
            onClick={onClose}
            aria-label="Close quick jump"
            className="inline-flex min-h-[36px] min-w-[36px] items-center justify-center rounded-md text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200 sm:min-h-0 sm:min-w-0 sm:p-1"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Results List */}
        <div className="max-h-[60dvh] overflow-y-auto divide-y divide-zinc-900/70">
          {items.length === 0 ? (
            <div className="px-4 py-8 text-center text-xs text-zinc-500">
              {loading
                ? "Searching project index..."
                : `No matches for "${query.trim()}".`}
            </div>
          ) : (
            items.map((item, idx) => {
              const selected = idx === clampedIndex;
              const showHeader = item.group !== lastGroup;
              lastGroup = item.group;
              const groupTitle =
                item.group === "view"
                  ? "Views"
                  : item.group === "instance_settings"
                    ? "Instance & Account"
                    : item.group === "project"
                      ? "Projects"
                      : "Project Search (FTS5)";

              return (
                <div key={item.id}>
                  {showHeader && renderGroupHeader(groupTitle)}
                  <button
                    type="button"
                    onMouseEnter={() => setActiveIndex(idx)}
                    onClick={() => activateItem(item)}
                    className={`flex min-h-[44px] w-full items-center justify-between gap-3 px-3.5 py-2 text-left transition ${
                      selected
                        ? "bg-zinc-800/90 text-zinc-100"
                        : "text-zinc-300 hover:bg-zinc-900/80"
                    }`}
                  >
                    <div className="flex min-w-0 flex-1 items-center gap-2.5">
                      {item.group === "view" && (
                        <item.icon className="h-4 w-4 shrink-0 text-zinc-400" />
                      )}
                      {item.group === "instance_settings" && (
                        <item.icon className="h-4 w-4 shrink-0 text-indigo-400" />
                      )}
                      {item.group === "project" && (
                        <FolderGit2
                          className={`h-4 w-4 shrink-0 ${
                            item.project.id === activeProjectId
                              ? "text-emerald-400"
                              : "text-zinc-500"
                          }`}
                        />
                      )}
                      {item.group === "search" && (
                        <span
                          className={`shrink-0 rounded border px-1.5 py-0.5 font-mono text-[10px] ${
                            item.hit.entity_kind === "artifact"
                              ? "border-emerald-500/40 bg-emerald-500/15 text-emerald-300"
                              : "border-zinc-700 bg-zinc-900 text-zinc-300"
                          }`}
                        >
                          {item.hit.code || item.hit.entity_kind}
                        </span>
                      )}
                      <div className="min-w-0 flex-1">
                        <div className="truncate text-xs font-medium text-zinc-100">
                          {item.label}
                        </div>
                        {item.hint && (
                          <div className="truncate text-[11px] text-zinc-500">
                            {item.hint}
                          </div>
                        )}
                      </div>
                    </div>

                    <div className="flex shrink-0 items-center gap-1.5">
                      {item.group === "search" && (
                        <span className="text-[10px] uppercase text-zinc-500">
                          {item.hit.entity_kind}
                        </span>
                      )}
                      {selected && (
                        <CornerDownLeft className="h-3.5 w-3.5 text-zinc-400" />
                      )}
                    </div>
                  </button>
                </div>
              );
            })
          )}
        </div>

        {/* Keyboard Hints Footer */}
        <div className="hidden items-center justify-between border-t border-zinc-800/80 bg-zinc-950/90 px-3.5 py-2 text-[10px] text-zinc-500 sm:flex">
          <div className="flex items-center gap-3 font-mono">
            <span>
              <kbd className="rounded border border-zinc-800 bg-zinc-900 px-1 py-0.5 text-zinc-300">
                ↑↓
              </kbd>{" "}
              navigate
            </span>
            <span>
              <kbd className="rounded border border-zinc-800 bg-zinc-900 px-1 py-0.5 text-zinc-300">
                Enter
              </kbd>{" "}
              open
            </span>
            <span>
              <kbd className="rounded border border-zinc-800 bg-zinc-900 px-1 py-0.5 text-zinc-300">
                Esc
              </kbd>{" "}
              close
            </span>
          </div>
          <span className="font-mono text-zinc-600">Cmd+K / Ctrl+K</span>
        </div>
      </div>
    </div>
  );
}
