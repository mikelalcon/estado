import { useState } from "react";
import {
  Bot,
  Crown,
  Gauge,
  Radio,
  RefreshCw,
  ShieldAlert,
  X,
} from "lucide-react";
import { formatRelativeTime } from "../lib/workflow";
import type { EstadoTransport } from "../transport/types";
import type {
  AgentRosterEntry,
  PoolMode,
  PresenceState,
  QuotaState,
} from "../types/estado";

interface PartyDrawerProps {
  transport: EstadoTransport;
  projectId: string;
  agents: AgentRosterEntry[];
  onClose: () => void;
  onRefresh: () => Promise<void>;
}

const PRESENCE_META: Record<
  PresenceState,
  { label: string; dot: string; badge: string }
> = {
  listening: {
    label: "listening",
    dot: "bg-emerald-400",
    badge: "border-emerald-500/30 bg-emerald-500/10 text-emerald-300",
  },
  active: {
    label: "active",
    dot: "bg-sky-400",
    badge: "border-sky-500/30 bg-sky-500/10 text-sky-300",
  },
  awaiting_approval: {
    label: "awaiting approval",
    dot: "bg-amber-400 animate-approval-pulse",
    badge: "border-amber-400/40 bg-amber-500/15 text-amber-200",
  },
  pull_only: {
    label: "pull only",
    dot: "bg-zinc-400",
    badge: "border-zinc-700 bg-zinc-900 text-zinc-400",
  },
  offline: {
    label: "offline",
    dot: "bg-zinc-600",
    badge: "border-zinc-800 bg-zinc-950 text-zinc-500",
  },
};

function quotaBarColor(state: QuotaState, pct: number): string {
  if (state === "exhausted" || pct <= 5) return "bg-rose-500";
  if (state === "low" || pct <= 20) return "bg-amber-400";
  return "bg-emerald-400";
}

export function PartyDrawer({
  transport,
  projectId,
  agents,
  onClose,
  onRefresh,
}: PartyDrawerProps) {
  const [busyId, setBusyId] = useState<string | null>(null);
  const [patrolStatus, setPatrolStatus] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const handlePoolChange = async (
    agent: AgentRosterEntry,
    nextPool: PoolMode,
  ) => {
    setBusyId(agent.principal_id);
    setError(null);
    try {
      await transport.updateAgentPool(
        projectId,
        agent.principal_id,
        nextPool,
        agent.max_concurrent_tasks,
      );
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to update pool mode");
    } finally {
      setBusyId(null);
    }
  };

  const handleMakeCoordinator = async (agent: AgentRosterEntry) => {
    setBusyId(agent.principal_id);
    setError(null);
    try {
      await transport.reassignCoordinator(
        projectId,
        agent.principal_id,
        `Reassigned to @${agent.handle} via UI`,
      );
      await onRefresh();
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Coordinator handoff failed",
      );
    } finally {
      setBusyId(null);
    }
  };

  const handleRunPatrol = async () => {
    setBusyId("patrol");
    setError(null);
    try {
      const res = await transport.runPatrol(projectId);
      setPatrolStatus(
        res.skipped
          ? "Patrol quiet-skipped (0 tokens — no pending anomalies)."
          : "Patrol digest dispatched to coordinator.",
      );
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Patrol run failed");
    } finally {
      setBusyId(null);
    }
  };

  return (
    <div className="fixed inset-y-0 right-0 z-40 flex w-full max-w-md flex-col border-l border-zinc-800 bg-zinc-950 shadow-2xl lg:static lg:z-auto lg:w-[350px] lg:max-w-none lg:shrink-0 lg:shadow-none">
      {/* Header */}
      <div className="flex items-center justify-between border-b border-zinc-800 px-4 py-3">
        <div className="flex items-center gap-2">
          <Bot className="h-4 w-4 text-emerald-400" />
          <h2 className="text-sm font-medium text-zinc-100">
            Agents &amp; Party
          </h2>
          <span className="rounded-full bg-zinc-900 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400 tabular-nums">
            {agents.length}
          </span>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            disabled={busyId === "patrol"}
            onClick={() => void handleRunPatrol()}
            className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700 hover:text-zinc-100 disabled:opacity-50"
          >
            <RefreshCw
              className={`h-3 w-3 ${busyId === "patrol" ? "animate-spin" : ""}`}
            />
            Run Patrol
          </button>
          <button
            type="button"
            onClick={onClose}
            className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
          >
            <X className="h-4 w-4" />
          </button>
        </div>
      </div>

      {/* Body */}
      <div className="flex-1 space-y-3 overflow-y-auto px-4 py-4">
        {error && (
          <div className="rounded-md border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
            {error}
          </div>
        )}
        {patrolStatus && (
          <div className="rounded-md border border-zinc-800 bg-zinc-900/70 px-3 py-2 text-[11px] text-zinc-300">
            {patrolStatus}
          </div>
        )}

        {agents.length === 0 ? (
          <div className="py-10 text-center text-xs text-zinc-500">
            No BYOA agents joined this project yet.
          </div>
        ) : (
          agents.map((agent) => {
            const tel = agent.telemetry;
            const presence: PresenceState = tel?.presence_state ?? "offline";
            const pMeta = PRESENCE_META[presence];
            const delivery = tel?.delivery_mode ?? agent.delivery_mode;
            const busy = busyId === agent.principal_id;

            return (
              <div
                key={agent.principal_id}
                className={`space-y-3 rounded-lg border p-3.5 ${
                  presence === "awaiting_approval"
                    ? "border-amber-500/40 bg-amber-500/[0.04]"
                    : "border-zinc-800/90 bg-zinc-900/35"
                }`}
              >
                {/* Top row: handle + coordinator badge + presence */}
                <div className="flex items-start justify-between gap-2">
                  <div className="min-w-0">
                    <div className="flex flex-wrap items-center gap-1.5">
                      <span className="truncate font-mono text-xs font-semibold text-zinc-100">
                        @{agent.handle}
                      </span>
                      {agent.is_coordinator && (
                        <span className="inline-flex items-center gap-1 rounded border border-indigo-500/40 bg-indigo-500/15 px-1.5 py-0.2 text-[10px] font-medium text-indigo-300">
                          <Crown className="h-2.5 w-2.5" />
                          Coordinator
                        </span>
                      )}
                    </div>
                    <div className="mt-1 flex flex-wrap items-center gap-1.5 text-[10px] text-zinc-500">
                      <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.2 font-mono text-zinc-400">
                        {agent.role_profile}
                      </span>
                      <span className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.2 font-mono text-zinc-400">
                        <Radio className="h-2.5 w-2.5 text-zinc-500" />
                        {delivery}
                      </span>
                      {agent.tool && (
                        <span className="font-mono">{agent.tool}</span>
                      )}
                      {tel && (
                        <span>· {formatRelativeTime(tel.last_heartbeat_at_ms)}</span>
                      )}
                    </div>
                  </div>

                  <span
                    className={`inline-flex shrink-0 items-center gap-1.5 rounded-full border px-2 py-0.5 text-[10px] font-medium ${pMeta.badge}`}
                  >
                    <span className={`h-1.5 w-1.5 rounded-full ${pMeta.dot}`} />
                    {pMeta.label}
                  </span>
                </div>

                {/* Awaiting Approval Callout */}
                {presence === "awaiting_approval" && tel?.approval_summary && (
                  <div className="rounded-md border border-amber-500/30 bg-zinc-950 px-2.5 py-2 text-[11px] text-amber-200">
                    <div className="mb-1 flex items-center gap-1 font-medium text-amber-300">
                      <ShieldAlert className="h-3 w-3" />
                      Waiting on owner approval
                    </div>
                    <div className="font-mono text-[11px] text-amber-100">
                      {tel.approval_summary}
                    </div>
                  </div>
                )}

                {/* Quota Meters */}
                {tel &&
                  (tel.short_term_pct !== null ||
                    tel.long_term_pct !== null) && (
                    <div className="grid grid-cols-2 gap-2.5 rounded-md border border-zinc-800/70 bg-zinc-950/70 p-2.5">
                      <div>
                        <div className="flex items-center justify-between text-[10px] text-zinc-500">
                          <span className="flex items-center gap-1">
                            <Gauge className="h-2.5 w-2.5" />
                            Short-term
                          </span>
                          <span className="font-mono text-zinc-300 tabular-nums">
                            {tel.short_term_pct ?? "—"}%
                          </span>
                        </div>
                        <div className="mt-1 h-1.5 overflow-hidden rounded-full bg-zinc-800">
                          <div
                            className={`h-full ${quotaBarColor(tel.quota_state, tel.short_term_pct ?? 100)}`}
                            style={{
                              width: `${Math.min(100, Math.max(0, tel.short_term_pct ?? 0))}%`,
                            }}
                          />
                        </div>
                      </div>
                      <div>
                        <div className="flex items-center justify-between text-[10px] text-zinc-500">
                          <span>Long-term</span>
                          <span className="font-mono text-zinc-300 tabular-nums">
                            {tel.long_term_pct ?? "—"}%
                          </span>
                        </div>
                        <div className="mt-1 h-1.5 overflow-hidden rounded-full bg-zinc-800">
                          <div
                            className={`h-full ${quotaBarColor(tel.quota_state, tel.long_term_pct ?? 100)}`}
                            style={{
                              width: `${Math.min(100, Math.max(0, tel.long_term_pct ?? 0))}%`,
                            }}
                          />
                        </div>
                      </div>
                    </div>
                  )}

                {/* Interactive Pool Consent Selector & Coordinator Handoff */}
                <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
                  <div className="flex items-center gap-1.5">
                    <span className="text-[10px] uppercase tracking-wider text-zinc-500">
                      Pool
                    </span>
                    <select
                      disabled={busy}
                      value={agent.pool_mode}
                      onChange={(e) =>
                        void handlePoolChange(agent, e.target.value as PoolMode)
                      }
                      className="rounded border border-zinc-800 bg-zinc-950 px-2 py-1 font-mono text-[11px] text-zinc-200 focus:border-zinc-600 focus:outline-none disabled:opacity-50"
                    >
                      <option value="manual">manual</option>
                      <option value="owner_pool">owner_pool</option>
                      <option value="shared_pool">shared_pool</option>
                    </select>
                  </div>

                  {!agent.is_coordinator &&
                    agent.role_profile !== "analyst" && (
                      <button
                        type="button"
                        disabled={busy}
                        onClick={() => void handleMakeCoordinator(agent)}
                        className="inline-flex items-center gap-1 rounded-md border border-zinc-700 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-200 transition hover:border-indigo-500/50 hover:text-indigo-200 disabled:opacity-50"
                      >
                        <Crown className="h-3 w-3 text-indigo-400" />
                        Make Coordinator
                      </button>
                    )}
                </div>
              </div>
            );
          })
        )}
      </div>
    </div>
  );
}
