import { useCallback, useEffect, useMemo, useState } from "react";
import {
  Activity,
  AlertTriangle,
  ArrowDownUp,
  ChevronDown,
  ChevronRight,
  Clock,
  Filter,
  Loader2,
  RefreshCw,
} from "lucide-react";
import { buildParticipantThemeMap, participantTheme } from "../lib/chatColors";
import { formatRelativeTime } from "../lib/workflow";
import type { EstadoTransport } from "../transport/types";
import type {
  AgentRosterEntry,
  EventEnvelope,
  Principal,
} from "../types/estado";
import { MarkdownText } from "./MarkdownText";

interface TimelineViewProps {
  transport: EstadoTransport;
  projectId: string;
  currentPrincipal: Principal;
  agents: AgentRosterEntry[];
  liveTick?: number;
  onOpenTask?: (taskId: string) => void;
}

type EventCategory =
  | "all"
  | "task"
  | "question"
  | "decision"
  | "message"
  | "agent"
  | "structure"
  | "other";

const CATEGORY_FILTERS: Array<{ key: EventCategory; label: string }> = [
  { key: "all", label: "All Events" },
  { key: "task", label: "Tasks" },
  { key: "question", label: "Questions" },
  { key: "decision", label: "Decisions" },
  { key: "message", label: "Chat" },
  { key: "agent", label: "Agents" },
  { key: "structure", label: "Epics & MS" },
];

function classifyEvent(ev: EventEnvelope): EventCategory {
  const kind = ev.kind.toLowerCase();
  const ek = (ev.entity_kind ?? "").toLowerCase();
  if (kind.startsWith("task.") || kind.startsWith("capsule.") || ek === "task") {
    return "task";
  }
  if (kind.startsWith("question.") || ek === "question") return "question";
  if (kind.startsWith("decision.") || ek === "decision") return "decision";
  if (
    kind.startsWith("message.") ||
    kind.startsWith("thread.") ||
    kind.startsWith("room.") ||
    ek === "message"
  ) {
    return "message";
  }
  if (kind.startsWith("agent.") || kind.startsWith("membership.")) {
    return "agent";
  }
  if (
    kind.startsWith("epic.") ||
    kind.startsWith("milestone.") ||
    ek === "epic" ||
    ek === "milestone"
  ) {
    return "structure";
  }
  return "other";
}

function eventBadgeClass(category: EventCategory): string {
  switch (category) {
    case "task":
      return "border-sky-500/35 bg-sky-500/10 text-sky-300";
    case "question":
      return "border-rose-500/35 bg-rose-500/10 text-rose-300";
    case "decision":
      return "border-emerald-500/35 bg-emerald-500/10 text-emerald-300";
    case "message":
      return "border-indigo-500/35 bg-indigo-500/10 text-indigo-300";
    case "agent":
      return "border-amber-500/35 bg-amber-500/10 text-amber-300";
    case "structure":
      return "border-violet-500/35 bg-violet-500/10 text-violet-300";
    default:
      return "border-zinc-700 bg-zinc-900 text-zinc-300";
  }
}

function payloadString(
  payload: Record<string, unknown> | null | undefined,
  keys: string[],
): string | null {
  if (!payload || typeof payload !== "object") return null;
  for (const key of keys) {
    const val = payload[key];
    if (typeof val === "string" && val.trim().length > 0) {
      return val.trim();
    }
  }
  return null;
}

function summarizePayload(ev: EventEnvelope): {
  headline: string | null;
  detail: string | null;
  code: string | null;
} {
  const p = ev.payload;
  const code = payloadString(p, ["code"]);
  const title = payloadString(p, ["title", "name", "thread_title", "slug"]);
  const status = payloadString(p, ["status", "to_status", "verdict", "role"]);
  const detail = payloadString(p, [
    "note",
    "status_msg",
    "body",
    "reason",
    "summary",
    "answer_summary",
    "handoff_note",
    "stall_reason",
  ]);

  const parts: string[] = [];
  if (title) parts.push(title);
  if (status) parts.push(`→ ${status}`);
  if (typeof p?.pct === "number") parts.push(`${p.pct}%`);

  return {
    headline: parts.length > 0 ? parts.join(" · ") : null,
    detail,
    code,
  };
}

export function TimelineView({
  transport,
  projectId,
  currentPrincipal,
  agents,
  liveTick = 0,
  onOpenTask,
}: TimelineViewProps) {
  const [events, setEvents] = useState<EventEnvelope[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [order, setOrder] = useState<"desc" | "asc">("desc");
  const [limit, setLimit] = useState(100);
  const [category, setCategory] = useState<EventCategory>("all");
  const [query, setQuery] = useState("");
  const [expandedPayloadIds, setExpandedPayloadIds] = useState<
    Record<string, boolean>
  >({});

  const loadEvents = useCallback(
    async (silent = false) => {
      if (!projectId) return;
      if (!silent) setLoading(true);
      else setRefreshing(true);
      setError(null);
      try {
        const list = await transport.listEvents(projectId, {
          limit,
          order,
        });
        setEvents(list);
      } catch (err) {
        setError(
          err instanceof Error ? err.message : "Failed to load activity events",
        );
      } finally {
        setLoading(false);
        setRefreshing(false);
      }
    },
    [transport, projectId, limit, order],
  );

  useEffect(() => {
    void loadEvents(false);
  }, [loadEvents]);

  useEffect(() => {
    if (liveTick > 0) {
      void loadEvents(true);
    }
  }, [liveTick, loadEvents]);

  const principalLabelById = useMemo(() => {
    const map = new Map<string, string>();
    map.set(currentPrincipal.id, `@${currentPrincipal.handle}`);
    for (const a of agents) {
      map.set(a.principal_id, `@${a.handle}`);
    }
    return map;
  }, [agents, currentPrincipal]);

  const themeByPrincipalId = useMemo(
    () =>
      buildParticipantThemeMap(
        [
          ...agents.map((a) => a.principal_id),
          ...events.map((e) => e.actor_principal_id),
        ],
        currentPrincipal.id,
      ),
    [agents, events, currentPrincipal.id],
  );

  const filteredEvents = useMemo(() => {
    const q = query.trim().toLowerCase();
    return events.filter((ev) => {
      if (category !== "all" && classifyEvent(ev) !== category) return false;
      if (!q) return true;
      const actor =
        ev.actor_handle ??
        principalLabelById.get(ev.actor_principal_id) ??
        ev.actor_principal_id;
      const hay = [
        String(ev.seq),
        ev.kind,
        ev.entity_kind ?? "",
        ev.entity_id ?? "",
        actor,
        JSON.stringify(ev.payload ?? {}),
      ]
        .join(" ")
        .toLowerCase();
      return hay.includes(q);
    });
  }, [events, category, query, principalLabelById]);

  const countsByCategory = useMemo(() => {
    const counts: Record<EventCategory, number> = {
      all: events.length,
      task: 0,
      question: 0,
      decision: 0,
      message: 0,
      agent: 0,
      structure: 0,
      other: 0,
    };
    for (const ev of events) {
      counts[classifyEvent(ev)] += 1;
    }
    return counts;
  }, [events]);

  return (
    <div className="flex h-full w-full flex-col overflow-hidden">
      {/* Header Bar */}
      <div className="flex shrink-0 flex-wrap items-center justify-between gap-3 border-b border-zinc-800/80 px-5 py-3">
        <div>
          <h1 className="flex items-center gap-2 text-sm font-medium text-zinc-100">
            <Activity className="h-4 w-4 text-sky-400" />
            Activity &amp; Timeline
            <span className="rounded-full bg-zinc-800 px-1.5 py-0.5 font-mono text-[10px] text-zinc-300 tabular-nums">
              {filteredEvents.length}
            </span>
          </h1>
          <p className="mt-0.5 text-xs text-zinc-500">
            Append-only project event log across tasks, questions, decisions,
            agents, and rooms.
          </p>
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <input
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Filter by kind, actor, payload..."
            className="w-52 rounded-md border border-zinc-800 bg-zinc-900/70 px-2.5 py-1 text-xs text-zinc-100 placeholder-zinc-500 focus:border-zinc-600 focus:outline-none"
          />

          <button
            type="button"
            onClick={() => setOrder((prev) => (prev === "desc" ? "asc" : "desc"))}
            title="Toggle chronological order"
            className="inline-flex items-center gap-1.5 rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1 text-xs text-zinc-300 transition hover:border-zinc-700 hover:text-zinc-100"
          >
            <ArrowDownUp className="h-3.5 w-3.5 text-zinc-400" />
            {order === "desc" ? "Newest first" : "Oldest first"}
          </button>

          <select
            value={limit}
            onChange={(e) => setLimit(Number(e.target.value))}
            aria-label="Event limit"
            className="rounded-md border border-zinc-800 bg-zinc-900 px-2 py-1 font-mono text-xs text-zinc-300 focus:border-zinc-600 focus:outline-none"
          >
            <option value={50}>50 events</option>
            <option value={100}>100 events</option>
            <option value={200}>200 events</option>
          </select>

          <button
            type="button"
            disabled={refreshing}
            onClick={() => void loadEvents(true)}
            className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1 text-xs text-zinc-300 transition hover:border-zinc-700 hover:text-zinc-100 disabled:opacity-50"
          >
            <RefreshCw
              className={`h-3.5 w-3.5 ${refreshing ? "animate-spin" : ""}`}
            />
            Refresh
          </button>
        </div>
      </div>

      {/* Type Filter Strip */}
      <div className="flex shrink-0 flex-wrap items-center gap-1.5 border-b border-zinc-800/70 bg-zinc-950/70 px-5 py-2">
        <Filter className="mr-1 h-3 w-3 text-zinc-500" />
        {CATEGORY_FILTERS.map((f) => {
          const active = category === f.key;
          const count = countsByCategory[f.key];
          return (
            <button
              key={f.key}
              type="button"
              onClick={() => setCategory(f.key)}
              className={`inline-flex items-center gap-1.5 rounded-md border px-2 py-0.5 text-[11px] font-medium transition ${
                active
                  ? "border-zinc-600 bg-zinc-800 text-zinc-100"
                  : "border-zinc-800/80 bg-zinc-900/40 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
              }`}
            >
              <span>{f.label}</span>
              <span className="font-mono text-[10px] text-zinc-500 tabular-nums">
                {count}
              </span>
            </button>
          );
        })}
      </div>

      {error && (
        <div className="mx-5 mt-3 flex shrink-0 items-center gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
          <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
          <span>{error}</span>
        </div>
      )}

      {/* Events Feed */}
      <div className="min-h-0 flex-1 overflow-y-auto px-5 py-4">
        {loading && events.length === 0 ? (
          <div className="flex items-center gap-2 py-10 text-xs text-zinc-500">
            <Loader2 className="h-4 w-4 animate-spin" />
            Loading project timeline...
          </div>
        ) : filteredEvents.length === 0 ? (
          <div className="rounded-lg border border-dashed border-zinc-800 bg-zinc-900/20 px-4 py-10 text-center text-xs text-zinc-500">
            No matching events found.
          </div>
        ) : (
          <div className="relative space-y-2">
            {filteredEvents.map((ev) => {
              const cat = classifyEvent(ev);
              const badgeCls = eventBadgeClass(cat);
              const actorHandle =
                (ev.actor_handle
                  ? ev.actor_handle.startsWith("@")
                    ? ev.actor_handle
                    : `@${ev.actor_handle}`
                  : null) ??
                payloadString(ev.payload, ["actor_handle", "handle"]) ??
                principalLabelById.get(ev.actor_principal_id) ??
                ev.actor_principal_id;
              const normalizedActor = actorHandle.startsWith("@")
                ? actorHandle
                : `@${actorHandle}`;
              const theme = participantTheme(
                ev.actor_principal_id,
                currentPrincipal.id,
                themeByPrincipalId,
              );
              const { headline, detail, code } = summarizePayload(ev);
              const expanded = Boolean(expandedPayloadIds[ev.id]);
              const hasPayloadKeys =
                ev.payload &&
                typeof ev.payload === "object" &&
                Object.keys(ev.payload).length > 0;

              return (
                <div
                  key={ev.id}
                  className="rounded-lg border border-zinc-800/85 bg-zinc-900/30 px-3.5 py-2.5 transition hover:border-zinc-700/80 hover:bg-zinc-900/50"
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-mono text-[10px] text-zinc-500 tabular-nums">
                        #{ev.seq}
                      </span>
                      <span
                        className={`rounded border px-1.5 py-0.5 font-mono text-[10px] font-medium ${badgeCls}`}
                      >
                        {ev.kind}
                      </span>
                      <span
                        className={`rounded border px-1.5 py-0.5 font-mono text-[10px] ${theme.chip}`}
                      >
                        {normalizedActor}
                      </span>
                      {(ev.entity_kind || code) && (
                        <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                          {ev.entity_kind ?? "entity"}
                          {code ? ` ${code}` : ev.entity_id ? ` · ${ev.entity_id.slice(0, 12)}` : ""}
                        </span>
                      )}
                      {ev.entity_kind === "task" && ev.entity_id && onOpenTask && (
                        <button
                          type="button"
                          onClick={() => onOpenTask(ev.entity_id!)}
                          className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 text-[10px] text-sky-300 transition hover:border-sky-500/40 hover:bg-sky-500/10"
                        >
                          Open Task
                        </button>
                      )}
                    </div>

                    <div className="flex items-center gap-2 text-[11px] text-zinc-500">
                      <span
                        title={new Date(ev.created_at_ms).toISOString()}
                        className="inline-flex items-center gap-1 tabular-nums"
                      >
                        <Clock className="h-3 w-3 text-zinc-600" />
                        {formatRelativeTime(ev.created_at_ms)}
                      </span>
                      {hasPayloadKeys && (
                        <button
                          type="button"
                          onClick={() =>
                            setExpandedPayloadIds((prev) => ({
                              ...prev,
                              [ev.id]: !prev[ev.id],
                            }))
                          }
                          className="inline-flex items-center gap-0.5 rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400 hover:text-zinc-200"
                        >
                          {expanded ? (
                            <ChevronDown className="h-2.5 w-2.5" />
                          ) : (
                            <ChevronRight className="h-2.5 w-2.5" />
                          )}
                          JSON
                        </button>
                      )}
                    </div>
                  </div>

                  {headline && (
                    <div className="mt-1.5 text-xs font-medium text-zinc-200">
                      {headline}
                    </div>
                  )}

                  {detail && (
                    <MarkdownText
                      text={detail}
                      compact
                      className="mt-1 text-zinc-400"
                    />
                  )}

                  {expanded && hasPayloadKeys && (
                    <pre className="mt-2 overflow-x-auto rounded-md border border-zinc-800/80 bg-zinc-950 px-2.5 py-2 font-mono text-[10px] leading-relaxed text-zinc-400">
                      {JSON.stringify(ev.payload, null, 2)}
                    </pre>
                  )}
                </div>
              );
            })}
          </div>
        )}
      </div>
    </div>
  );
}
