import { useState } from "react";
import {
  Bot,
  Check,
  Copy,
  Crown,
  Gauge,
  KeyRound,
  Plus,
  Radio,
  RefreshCw,
  ShieldAlert,
  UserMinus,
  X,
} from "lucide-react";
import { formatRelativeTime, generateAgentSlug } from "../lib/workflow";
import type { EstadoTransport } from "../transport/types";
import type {
  AgentRoleProfile,
  AgentRosterEntry,
  DeliveryMode,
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

  // Add BYOA Agent form state
  const [showAddForm, setShowAddForm] = useState(false);
  const [slug, setSlug] = useState("");
  const [slugEdited, setSlugEdited] = useState(false);
  const [tool, setTool] = useState("agy");
  const [customTool, setCustomTool] = useState("");
  const [roleProfile, setRoleProfile] = useState<AgentRoleProfile>("worker");
  const [poolMode, setPoolMode] = useState<PoolMode>("owner_pool");
  const [deliveryMode, setDeliveryMode] = useState<DeliveryMode>("push");
  const [maxConcurrent, setMaxConcurrent] = useState(1);
  const [joining, setJoining] = useState(false);

  const existingHandles = agents.map((a) => a.handle);
  const resolvedToolPrefix = (nextTool: string, nextCustom: string) =>
    nextTool === "custom" ? nextCustom.trim() || "agent" : nextTool;

  const openAddAgentForm = () => {
    const nextTool = tool;
    setSlug(
      generateAgentSlug(
        resolvedToolPrefix(nextTool, customTool),
        existingHandles,
      ),
    );
    setSlugEdited(false);
    setShowAddForm(true);
  };

  // One-time minted credential banner
  const [mintedCred, setMintedCred] = useState<{
    handle: string;
    token: string;
  } | null>(null);
  const [copiedField, setCopiedField] = useState<"token" | "export" | null>(
    null,
  );

  const copyToClipboard = async (field: "token" | "export", value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedField(field);
      setTimeout(() => {
        setCopiedField((curr) => (curr === field ? null : curr));
      }, 1800);
    } catch {
      // ignore
    }
  };

  const handleJoinAgent = async (e: React.FormEvent) => {
    e.preventDefault();
    const cleanSlug = slug.trim().toLowerCase();
    if (!cleanSlug) return;
    setJoining(true);
    setError(null);
    try {
      const resolvedTool =
        tool === "custom" ? customTool.trim() || "custom" : tool;
      const res = await transport.joinAgent(projectId, {
        slug: cleanSlug,
        tool: resolvedTool,
        role_profile: roleProfile,
        pool_mode: poolMode,
        delivery_mode: deliveryMode,
        max_concurrent_tasks: Math.max(1, maxConcurrent),
      });
      setMintedCred({
        handle: res.agent.handle,
        token: res.token,
      });
      setSlug("");
      setSlugEdited(false);
      setCustomTool("");
      setShowAddForm(false);
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to join agent");
    } finally {
      setJoining(false);
    }
  };

  const handleLeaveAgent = async (agent: AgentRosterEntry) => {
    setBusyId(agent.principal_id);
    setError(null);
    try {
      await transport.leaveAgent(projectId, agent.principal_id);
      await onRefresh();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to remove agent");
    } finally {
      setBusyId(null);
    }
  };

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
        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={() => {
              if (showAddForm) setShowAddForm(false);
              else openAddAgentForm();
            }}
            className="inline-flex items-center gap-1 rounded-md border border-emerald-500/40 bg-emerald-500/10 px-2 py-1 text-[11px] font-medium text-emerald-300 transition hover:bg-emerald-500/20"
          >
            <Plus className="h-3 w-3" />
            Add Agent
          </button>
          <button
            type="button"
            disabled={busyId === "patrol"}
            onClick={() => void handleRunPatrol()}
            title="Run Patrol"
            className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700 hover:text-zinc-100 disabled:opacity-50"
          >
            <RefreshCw
              className={`h-3 w-3 ${busyId === "patrol" ? "animate-spin" : ""}`}
            />
            Patrol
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

        {/* One-Time Agent Token Banner */}
        {mintedCred && (
          <div className="space-y-2 rounded-lg border border-emerald-500/40 bg-emerald-500/[0.07] p-3">
            <div className="flex items-start justify-between gap-2">
              <div className="flex items-center gap-1.5 text-xs font-medium text-emerald-200">
                <KeyRound className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
                <span>
                  Joined <span className="font-mono">@{mintedCred.handle}</span>
                </span>
              </div>
              <button
                type="button"
                onClick={() => setMintedCred(null)}
                className="rounded p-0.5 text-emerald-400/70 hover:text-emerald-200"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
            <p className="text-[11px] text-emerald-300/90">
              One-time agent token — copy now, it won&apos;t be shown again:
            </p>
            <div className="break-all rounded border border-zinc-800 bg-zinc-950 px-2 py-1.5 font-mono text-[11px] text-emerald-300">
              {mintedCred.token}
            </div>
            <div className="break-all rounded border border-zinc-800/80 bg-zinc-950/80 px-2 py-1.5 font-mono text-[10px] text-zinc-300">
              export ESTADO_TOKEN={mintedCred.token}
            </div>
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={() => void copyToClipboard("token", mintedCred.token)}
                className="inline-flex flex-1 items-center justify-center gap-1 rounded-md bg-emerald-500 px-2.5 py-1.5 text-[11px] font-medium text-zinc-950 hover:bg-emerald-400"
              >
                {copiedField === "token" ? (
                  <>
                    <Check className="h-3 w-3" />
                    Copied Token
                  </>
                ) : (
                  <>
                    <Copy className="h-3 w-3" />
                    Copy Token
                  </>
                )}
              </button>
              <button
                type="button"
                onClick={() =>
                  void copyToClipboard(
                    "export",
                    `export ESTADO_TOKEN=${mintedCred.token}`,
                  )
                }
                className="inline-flex items-center gap-1 rounded-md border border-zinc-700 bg-zinc-900 px-2.5 py-1.5 text-[11px] text-zinc-200 hover:bg-zinc-800"
              >
                {copiedField === "export" ? (
                  <>
                    <Check className="h-3 w-3 text-emerald-400" />
                    Copied
                  </>
                ) : (
                  <>
                    <Copy className="h-3 w-3" />
                    Copy export
                  </>
                )}
              </button>
            </div>
          </div>
        )}

        {/* Inline + Add Agent Form */}
        {showAddForm && (
          <form
            onSubmit={handleJoinAgent}
            className="space-y-2.5 rounded-lg border border-zinc-700/80 bg-zinc-900/60 p-3"
          >
            <div className="flex items-center justify-between">
              <span className="text-xs font-medium text-zinc-100">
                Add BYOA Agent
              </span>
              <button
                type="button"
                onClick={() => setShowAddForm(false)}
                className="rounded p-0.5 text-zinc-500 hover:text-zinc-200"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>

            <div className="grid grid-cols-2 gap-2">
              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">Tool</label>
                <select
                  value={tool}
                  onChange={(e) => {
                    const nextTool = e.target.value;
                    setTool(nextTool);
                    if (!slugEdited) {
                      setSlug(
                        generateAgentSlug(
                          resolvedToolPrefix(nextTool, customTool),
                          existingHandles,
                        ),
                      );
                    }
                  }}
                  className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 font-mono text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                >
                  <option value="agy">agy</option>
                  <option value="claude">claude</option>
                  <option value="codex">codex</option>
                  <option value="custom">custom</option>
                </select>
              </div>
              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">Role</label>
                <select
                  value={roleProfile}
                  onChange={(e) =>
                    setRoleProfile(e.target.value as AgentRoleProfile)
                  }
                  className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 font-mono text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                >
                  <option value="worker">worker</option>
                  <option value="coordinator">coordinator</option>
                  <option value="reviewer">reviewer</option>
                  <option value="analyst">analyst</option>
                  <option value="generalist">generalist</option>
                </select>
              </div>
            </div>

            {tool === "custom" && (
              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  Custom Tool Name
                </label>
                <input
                  type="text"
                  value={customTool}
                  onChange={(e) => {
                    const nextCustom = e.target.value;
                    setCustomTool(nextCustom);
                    if (!slugEdited) {
                      setSlug(
                        generateAgentSlug(
                          resolvedToolPrefix("custom", nextCustom),
                          existingHandles,
                        ),
                      );
                    }
                  }}
                  placeholder="e.g. aider, cursor-cli"
                  className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>
            )}

            <div className="space-y-1">
              <label className="text-[11px] text-zinc-400">
                Agent Slug (auto-generated, editable)
              </label>
              <div className="flex items-center gap-1.5">
                <input
                  type="text"
                  required
                  value={slug}
                  onChange={(e) => {
                    const next = e.target.value;
                    setSlug(next);
                    setSlugEdited(next.trim().length > 0);
                  }}
                  placeholder="agy-owl, claude-fox, codex-bear"
                  className="min-w-0 flex-1 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
                <button
                  type="button"
                  title="Generate another slug"
                  onClick={() => {
                    const next = generateAgentSlug(
                      resolvedToolPrefix(tool, customTool),
                      [...existingHandles, slug],
                    );
                    setSlug(next);
                    setSlugEdited(false);
                  }}
                  className="rounded-md border border-zinc-800 bg-zinc-950 p-1.5 text-zinc-400 transition hover:border-zinc-700 hover:text-zinc-100"
                >
                  <RefreshCw className="h-3.5 w-3.5" />
                </button>
              </div>
            </div>

            <div className="space-y-1">
              <label className="text-[11px] text-zinc-400">
                Pool Consent Mode
              </label>
              <select
                value={poolMode}
                onChange={(e) => setPoolMode(e.target.value as PoolMode)}
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
              >
                <option value="owner_pool">
                  owner_pool — Auto-pull your assigned &amp; pool tasks (default)
                </option>
                <option value="manual">
                  manual — Only work on tasks explicitly assigned to it
                </option>
                <option value="shared_pool">
                  shared_pool — Eligible for any shared team task
                </option>
              </select>
            </div>

            <div className="grid grid-cols-2 gap-2">
              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  Delivery Mode
                </label>
                <select
                  value={deliveryMode}
                  onChange={(e) =>
                    setDeliveryMode(e.target.value as DeliveryMode)
                  }
                  className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 font-mono text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                >
                  <option value="push">push</option>
                  <option value="cron">cron</option>
                  <option value="runner">runner</option>
                  <option value="pull_only">pull_only</option>
                </select>
              </div>
              <div className="space-y-1">
                <label className="text-[11px] text-zinc-400">
                  Max Concurrent
                </label>
                <input
                  type="number"
                  min={1}
                  max={16}
                  value={maxConcurrent}
                  onChange={(e) =>
                    setMaxConcurrent(Math.max(1, Number(e.target.value) || 1))
                  }
                  className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                />
              </div>
            </div>

            <div className="flex justify-end gap-2 pt-1">
              <button
                type="button"
                onClick={() => setShowAddForm(false)}
                className="rounded-md border border-zinc-800 px-2.5 py-1.5 text-[11px] text-zinc-400 hover:text-zinc-200"
              >
                Cancel
              </button>
              <button
                type="submit"
                disabled={joining || !slug.trim()}
                className="rounded-md bg-emerald-500 px-3 py-1.5 text-[11px] font-medium text-zinc-950 hover:bg-emerald-400 disabled:opacity-50"
              >
                {joining ? "Joining..." : "Join & Mint Token"}
              </button>
            </div>
          </form>
        )}

        {agents.length === 0 ? (
          <div className="rounded-lg border border-dashed border-zinc-800 bg-zinc-900/20 px-4 py-8 text-center">
            <div className="text-xs text-zinc-400">
              No active agents joined
            </div>
            <p className="mt-1 text-[11px] text-zinc-500">
              Add your first BYOA agent to mint a scoped token and start
              dispatching work.
            </p>
            {!showAddForm && (
              <button
                type="button"
                onClick={openAddAgentForm}
                className="mt-3 inline-flex items-center gap-1.5 rounded-md bg-emerald-500 px-3 py-1.5 text-xs font-medium text-zinc-950 transition hover:bg-emerald-400"
              >
                <Plus className="h-3.5 w-3.5" />
                Add Agent
              </button>
            )}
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

                  <div className="flex items-center gap-1.5">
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
                    <button
                      type="button"
                      disabled={busy}
                      onClick={() => void handleLeaveAgent(agent)}
                      title={`Remove @${agent.handle} from project`}
                      className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-400 transition hover:border-rose-500/40 hover:text-rose-300 disabled:opacity-50"
                    >
                      <UserMinus className="h-3 w-3" />
                      Remove
                    </button>
                  </div>
                </div>
              </div>
            );
          })
        )}
      </div>
    </div>
  );
}
