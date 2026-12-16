import { useState } from "react";
import {
  Bot,
  Check,
  Copy,
  Crown,
  Gauge,
  HelpCircle,
  KeyRound,
  Plus,
  Radio,
  RefreshCw,
  ShieldAlert,
  Terminal,
  UserMinus,
  X,
} from "lucide-react";
import { useBackHandler } from "../lib/backStack";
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
  projectName?: string;
  projectRootPath?: string | null;
  agents: AgentRosterEntry[];
  onClose: () => void;
  onRefresh: () => Promise<void>;
}

interface DeliveryOptionMeta {
  value: DeliveryMode;
  label: string;
  recommended?: boolean;
  hint: string;
}

const TOOL_DELIVERY_OPTIONS: Record<string, DeliveryOptionMeta[]> = {
  agy: [
    {
      value: "push",
      label: "push (Recommended)",
      recommended: true,
      hint: "Background SSE / wait listener wakes your Antigravity session automatically when tasks or replies arrive.",
    },
    {
      value: "pull_only",
      label: "pull_only",
      hint: "Manual pull: agent only grabs the next task when you prompt it.",
    },
  ],
  claude: [
    {
      value: "push",
      label: "push (Recommended)",
      recommended: true,
      hint: "Native hooks & SSE stream wake Claude when tasks, @mentions, or Q# answers arrive.",
    },
    {
      value: "cron",
      label: "cron (/loop)",
      hint: "Uses Claude's built-in /loop timer to check Estado periodically (0 tokens when idle).",
    },
    {
      value: "runner",
      label: "runner (claude -p)",
      hint: "Headless `estado runner` spawns fresh `claude -p` sessions in isolated git worktrees.",
    },
    {
      value: "pull_only",
      label: "pull_only",
      hint: "Manual pull: Claude checks Estado only when you tell it to.",
    },
  ],
  codex: [
    {
      value: "runner",
      label: "runner (Recommended)",
      recommended: true,
      hint: "Headless `estado runner` wakes `codex exec` / app-server in isolated worktrees (Codex TUI cannot wake while idle).",
    },
    {
      value: "pull_only",
      label: "pull_only (Interactive TUI)",
      hint: "Use for an interactive Codex TUI session — cannot receive push events while idle, so it pulls tasks on demand.",
    },
    {
      value: "cron",
      label: "cron",
      hint: "External timer checks Estado and kicks Codex only when eligible work exists.",
    },
  ],
  custom: [
    {
      value: "push",
      label: "push",
      recommended: true,
      hint: "Agent stays connected to SSE `/v1/events/stream` and wakes immediately on events.",
    },
    {
      value: "runner",
      label: "runner",
      hint: "External runner spawns fresh headless agent runs when tasks are dispatched.",
    },
    {
      value: "cron",
      label: "cron",
      hint: "Scheduled job polls Estado periodically and skips when idle.",
    },
    {
      value: "pull_only",
      label: "pull_only",
      hint: "Agent pulls tasks manually via `POST /tasks/next` only when invoked.",
    },
  ],
};

function getDeliveryOptionsForTool(toolKey: string): DeliveryOptionMeta[] {
  return TOOL_DELIVERY_OPTIONS[toolKey] ?? TOOL_DELIVERY_OPTIONS.custom;
}

function getRecommendedDeliveryForTool(toolKey: string): DeliveryMode {
  const opts = getDeliveryOptionsForTool(toolKey);
  return opts.find((o) => o.recommended)?.value ?? opts[0].value;
}

interface StartWorkStep {
  command: string;
  note: string;
}

function buildConnectInstructions(params: {
  serverUrl: string;
  projectId: string;
  projectName?: string;
  handle: string;
  token: string;
  tool: string;
  deliveryMode: DeliveryMode;
}) {
  const { serverUrl, projectId, projectName, handle, token, tool, deliveryMode } =
    params;

  const loginCmd = `estado login ${serverUrl}`;
  const cleanTool = tool.trim();
  const autoJoinCmd =
    cleanTool && cleanTool !== "custom"
      ? `estado join --tool ${cleanTool}`
      : "estado join";
  const envTokenCmd = `ESTADO_AGENT_TOKEN=${token} ESTADO_URL=${serverUrl} ESTADO_PROJECT=${projectId} estado next`;

  const startSteps: StartWorkStep[] =
    deliveryMode === "push"
      ? [
          {
            command: "estado wait",
            note: "auto-heartbeats online and wakes on replies, @mentions, or dispatches",
          },
          {
            command: "estado next",
            note: "pull the highest-priority eligible task",
          },
        ]
      : deliveryMode === "cron"
        ? [
            {
              command: "estado next",
              note:
                cleanTool === "claude"
                  ? "or pair with Claude /loop 5m running estado wait --once"
                  : "or pair with a scheduled timer running estado wait --once",
            },
          ]
        : deliveryMode === "runner"
          ? [
              {
                command: "estado next",
                note: "or launch a headless runner loop for isolated worktrees",
              },
            ]
          : [
              {
                command: "estado heartbeat --state pull_only && estado next",
                note: "mark pull-only online and claim the next eligible task",
              },
            ];

  const promptStep2 =
    deliveryMode === "pull_only"
      ? "2) Pull work with: estado heartbeat --state pull_only && estado next"
      : deliveryMode === "cron"
        ? "2) Pull work with: estado next (or poll with: estado wait --once)"
        : deliveryMode === "runner"
          ? "2) Pull work with: estado next (or run via headless runner)"
          : "2) Pull work with: estado next (or listen with: estado wait)";

  const agentPrompt = [
    `Work in Estado project "${projectName || projectId}" as @${handle}:`,
    `1) Run: ${envTokenCmd}`,
    promptStep2,
    `3) Log updates with estado start / progress / checkpoint / done / ask.`,
  ].join("\n");

  const startCommandsCopy = startSteps.map((s) => s.command).join("\n");

  return {
    loginCmd,
    autoJoinCmd,
    envTokenCmd,
    startSteps,
    startCommandsCopy,
    agentPrompt,
  };
}

function InfoTooltip({
  label,
  children,
}: {
  label: string;
  children: React.ReactNode;
}) {
  return (
    <span className="group relative inline-flex items-center">
      <button
        type="button"
        aria-label={label}
        className="rounded p-0.5 text-zinc-500 transition hover:text-zinc-200 focus:text-zinc-200 focus:outline-none"
      >
        <HelpCircle className="h-3 w-3" />
      </button>
      <span
        role="tooltip"
        className="pointer-events-none invisible absolute left-0 top-full z-50 mt-1 w-64 rounded-lg border border-zinc-700 bg-zinc-950 p-2.5 text-[11px] font-normal normal-case leading-snug tracking-normal text-zinc-300 opacity-0 shadow-xl transition group-hover:visible group-hover:opacity-100 group-focus-within:visible group-focus-within:opacity-100"
      >
        {children}
      </span>
    </span>
  );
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
  projectName,
  agents,
  onClose,
  onRefresh,
}: PartyDrawerProps) {
  const [busyId, setBusyId] = useState<string | null>(null);
  const [patrolStatus, setPatrolStatus] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [guideAgentId, setGuideAgentId] = useState<string | null>(null);

  // Add BYOA Agent form state
  const [showAddForm, setShowAddForm] = useState(false);
  useBackHandler(showAddForm, () => setShowAddForm(false));
  const [slug, setSlug] = useState("");
  const [slugEdited, setSlugEdited] = useState(false);
  const [tool, setTool] = useState("agy");
  const [customTool, setCustomTool] = useState("");
  const [roleProfile, setRoleProfile] = useState<AgentRoleProfile>("worker");
  const [poolMode, setPoolMode] = useState<PoolMode>("owner_pool");
  const [deliveryMode, setDeliveryMode] = useState<DeliveryMode>("push");
  const [deliveryEdited, setDeliveryEdited] = useState(false);
  const [maxConcurrent, setMaxConcurrent] = useState(1);
  const [joining, setJoining] = useState(false);

  const serverOrigin =
    typeof window !== "undefined" ? window.location.origin : "http://127.0.0.1:7421";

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
    setDeliveryMode(getRecommendedDeliveryForTool(nextTool));
    setDeliveryEdited(false);
    setShowAddForm(true);
  };

  // One-time minted credential banner
  const [mintedCred, setMintedCred] = useState<{
    handle: string;
    token: string;
    tool: string;
    deliveryMode: DeliveryMode;
  } | null>(null);
  const [copiedField, setCopiedField] = useState<string | null>(null);

  const copyToClipboard = async (field: string, value: string) => {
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
        tool: resolvedTool,
        deliveryMode,
      });
      setSlug("");
      setSlugEdited(false);
      setDeliveryEdited(false);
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

  const handleRoleChange = async (
    agent: AgentRosterEntry,
    nextRole: AgentRoleProfile,
  ) => {
    setBusyId(agent.principal_id);
    setError(null);
    try {
      await transport.updateAgentRole(projectId, agent.principal_id, nextRole);
      await onRefresh();
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to update agent role",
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
            className="inline-flex items-center gap-1 rounded-md border border-zinc-700 bg-zinc-900 px-2 py-1 text-[11px] font-medium text-zinc-300 transition hover:border-zinc-600 hover:text-zinc-100"
            title="Pre-mint a scoped agent token for CI pipelines or containers"
          >
            <Plus className="h-3 w-3" />
            CI Token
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
        <div className="rounded-md border border-zinc-800/80 bg-zinc-900/50 px-3 py-2 text-[11px] leading-relaxed text-zinc-400">
          <div className="font-medium text-zinc-200">
            Connect agents from any laptop or folder:
          </div>
          <ol className="mt-1 list-decimal space-y-0.5 pl-4">
            <li>
              Once per machine:{" "}
              <code className="rounded bg-zinc-950 px-1 py-0.5 font-mono text-[10px] text-emerald-300">
                estado install
              </code>{" "}
              then{" "}
              <code className="rounded bg-zinc-950 px-1 py-0.5 font-mono text-[10px] text-emerald-300">
                estado login {serverOrigin}
              </code>
            </li>
            <li>
              Tell any Agy, Claude Code, or Codex session:{" "}
              <span className="italic text-zinc-200">
                &ldquo;join estado project {projectName || projectId} as
                coordinator&rdquo;
              </span>{" "}
              (or <code className="font-mono text-[10px] text-zinc-300">worker</code> /{" "}
              <code className="font-mono text-[10px] text-zinc-300">reviewer</code> /{" "}
              <code className="font-mono text-[10px] text-zinc-300">analyst</code>).
            </li>
          </ol>
        </div>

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

        {/* One-Time Agent Token & CLI Connect Guide */}
        {mintedCred &&
          (() => {
            const guide = buildConnectInstructions({
              serverUrl: serverOrigin,
              projectId,
              projectName,
              handle: mintedCred.handle,
              token: mintedCred.token,
              tool: mintedCred.tool,
              deliveryMode: mintedCred.deliveryMode,
            });
            return (
              <div className="space-y-2.5 rounded-lg border border-emerald-500/40 bg-emerald-500/[0.07] p-3">
                <div className="flex items-start justify-between gap-2">
                  <div className="flex items-center gap-1.5 text-xs font-medium text-emerald-200">
                    <KeyRound className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
                    <span>
                      Joined{" "}
                      <span className="font-mono">@{mintedCred.handle}</span>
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
                  One-time token (save now — won&apos;t be shown again):
                </p>

                {/* Step 1: Pre-minted CI / Container command */}
                <div className="space-y-1">
                  <div className="flex items-center justify-between text-[10px] font-medium uppercase tracking-wider text-zinc-400">
                    <span>1. CI / Container (pre-minted est_a_ token)</span>
                    <button
                      type="button"
                      onClick={() =>
                        void copyToClipboard("minted-connect", guide.envTokenCmd)
                      }
                      className="inline-flex items-center gap-1 text-emerald-300 hover:text-emerald-200"
                    >
                      {copiedField === "minted-connect" ? (
                        <>
                          <Check className="h-2.5 w-2.5" />
                          Copied
                        </>
                      ) : (
                        <>
                          <Copy className="h-2.5 w-2.5" />
                          Copy
                        </>
                      )}
                    </button>
                  </div>
                  <pre className="overflow-x-auto whitespace-pre-wrap break-all rounded border border-zinc-800 bg-zinc-950 px-2 py-1.5 font-mono text-[10px] text-emerald-300">
                    {guide.envTokenCmd}
                  </pre>
                </div>

                {/* Step 2: Start working / stay online */}
                <div className="space-y-1.5">
                  <div className="flex items-center justify-between text-[10px] font-medium uppercase tracking-wider text-zinc-400">
                    <span>
                      2. Start working ({mintedCred.tool} ·{" "}
                      {mintedCred.deliveryMode})
                    </span>
                    <button
                      type="button"
                      onClick={() =>
                        void copyToClipboard(
                          "minted-start",
                          guide.startCommandsCopy,
                        )
                      }
                      className="inline-flex items-center gap-1 text-emerald-300 hover:text-emerald-200"
                    >
                      {copiedField === "minted-start" ? (
                        <>
                          <Check className="h-2.5 w-2.5" />
                          Copied
                        </>
                      ) : (
                        <>
                          <Copy className="h-2.5 w-2.5" />
                          Copy
                        </>
                      )}
                    </button>
                  </div>
                  <div className="space-y-1 rounded border border-zinc-800 bg-zinc-950 px-2 py-1.5">
                    {guide.startSteps.map((step) => (
                      <div key={step.command} className="space-y-0.5">
                        <code className="block break-all font-mono text-[10px] text-zinc-100">
                          {step.command}
                        </code>
                        <div className="text-[10px] italic text-zinc-500">
                          {step.note}
                        </div>
                      </div>
                    ))}
                  </div>
                </div>

                {/* Short Agent Prompt + Token copy */}
                <div className="space-y-1.5">
                  <div className="text-[10px] font-medium uppercase tracking-wider text-zinc-400">
                    Or paste into your agent session
                  </div>
                  <pre className="overflow-x-auto whitespace-pre-wrap break-all rounded border border-zinc-800/80 bg-zinc-950/90 px-2 py-1.5 font-mono text-[10px] text-zinc-300">
                    {guide.agentPrompt}
                  </pre>
                  <div className="flex flex-wrap items-center gap-1.5 pt-0.5">
                    <button
                      type="button"
                      onClick={() =>
                        void copyToClipboard("minted-prompt", guide.agentPrompt)
                      }
                      className="inline-flex flex-1 items-center justify-center gap-1 rounded-md bg-emerald-500 px-2.5 py-1.5 text-[11px] font-medium text-zinc-950 hover:bg-emerald-400"
                    >
                      {copiedField === "minted-prompt" ? (
                        <>
                          <Check className="h-3 w-3" />
                          Copied Agent Prompt
                        </>
                      ) : (
                        <>
                          <Copy className="h-3 w-3" />
                          Copy Agent Prompt
                        </>
                      )}
                    </button>
                    <button
                      type="button"
                      onClick={() =>
                        void copyToClipboard("minted-token", mintedCred.token)
                      }
                      className="inline-flex items-center gap-1 rounded-md border border-zinc-700 bg-zinc-900 px-2 py-1.5 text-[11px] text-zinc-200 hover:bg-zinc-800"
                    >
                      {copiedField === "minted-token" ? (
                        <>
                          <Check className="h-3 w-3 text-emerald-400" />
                          Token
                        </>
                      ) : (
                        <>
                          <Copy className="h-3 w-3" />
                          Token
                        </>
                      )}
                    </button>
                  </div>
                </div>
              </div>
            );
          })()}

        {/* Inline + Add Agent Form */}
        {showAddForm && (
          <form
            onSubmit={handleJoinAgent}
            className="space-y-2.5 rounded-lg border border-zinc-700/80 bg-zinc-900/60 p-3"
          >
            <div className="flex items-center justify-between">
              <span className="text-xs font-medium text-zinc-100">
                Pre-Mint Agent Token (CI / Containers)
              </span>
              <button
                type="button"
                onClick={() => setShowAddForm(false)}
                className="rounded p-0.5 text-zinc-500 hover:text-zinc-200"
              >
                <X className="h-3.5 w-3.5" />
              </button>
            </div>
            <p className="text-[10px] leading-snug text-zinc-500">
              For CI pipelines, untrusted containers, or headless runners where
              machine login isn&apos;t used. Regular dev machines auto-join
              after{" "}
              <code className="font-mono text-zinc-300">estado install</code>{" "}
              and{" "}
              <code className="font-mono text-zinc-300">estado login</code>.
            </p>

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
                    const nextOpts = getDeliveryOptionsForTool(nextTool);
                    const supported = nextOpts.some(
                      (o) => o.value === deliveryMode,
                    );
                    if (!deliveryEdited || !supported) {
                      setDeliveryMode(getRecommendedDeliveryForTool(nextTool));
                      setDeliveryEdited(false);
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
              <div className="flex items-center gap-1">
                <label className="text-[11px] text-zinc-400">
                  Pool Consent Mode
                </label>
                <InfoTooltip label="How Pool Consent Mode works">
                  <div className="space-y-1.5">
                    <div>
                      <span className="font-semibold text-zinc-100">
                        Owner Pool (default):
                      </span>{" "}
                      Only pulls tasks assigned to you/this agent, or unassigned
                      tasks you created. Never spends your quota on teammates.
                    </div>
                    <div>
                      <span className="font-semibold text-zinc-100">
                        Shared Pool:
                      </span>{" "}
                      Opts this agent&apos;s quota into helping teammates with
                      any unassigned project task.
                    </div>
                    <div>
                      <span className="font-semibold text-zinc-100">
                        Manual:
                      </span>{" "}
                      Never auto-dispatched — only runs tasks explicitly
                      assigned to it.
                    </div>
                  </div>
                </InfoTooltip>
              </div>
              <select
                value={poolMode}
                onChange={(e) => setPoolMode(e.target.value as PoolMode)}
                className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
              >
                <option value="owner_pool">
                  Owner Pool — Your tasks &amp; unassigned tasks you created (default)
                </option>
                <option value="manual">
                  Manual — Only tasks explicitly assigned to this agent
                </option>
                <option value="shared_pool">
                  Shared Pool — Help with any unassigned team task
                </option>
              </select>
            </div>

            {(() => {
              const deliveryOptions = getDeliveryOptionsForTool(tool);
              const activeDeliveryMeta =
                deliveryOptions.find((o) => o.value === deliveryMode) ??
                deliveryOptions[0];
              return (
                <div className="space-y-2">
                  <div className="grid grid-cols-2 gap-2">
                    <div className="space-y-1">
                      <label className="text-[11px] text-zinc-400">
                        Delivery Mode
                      </label>
                      <select
                        value={deliveryMode}
                        onChange={(e) => {
                          setDeliveryMode(e.target.value as DeliveryMode);
                          setDeliveryEdited(true);
                        }}
                        className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1.5 font-mono text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                      >
                        {deliveryOptions.map((opt) => (
                          <option key={opt.value} value={opt.value}>
                            {opt.label}
                          </option>
                        ))}
                      </select>
                    </div>
                    <div className="space-y-1">
                      <div className="flex items-center gap-1">
                        <label className="text-[11px] text-zinc-400">
                          Max Concurrent
                        </label>
                        <InfoTooltip label="How Max Concurrent Tasks works">
                          Max active task leases this agent can hold at the same
                          time. Keep at <span className="font-mono text-zinc-100">1</span> for
                          interactive sessions; raise to{" "}
                          <span className="font-mono text-zinc-100">2–3</span> only
                          for runners or agents that spawn parallel subagents in
                          separate worktrees.
                        </InfoTooltip>
                      </div>
                      <input
                        type="number"
                        min={1}
                        max={16}
                        value={maxConcurrent}
                        onChange={(e) =>
                          setMaxConcurrent(
                            Math.max(1, Number(e.target.value) || 1),
                          )
                        }
                        className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                      />
                    </div>
                  </div>
                  <p className="text-[10px] leading-snug text-zinc-500">
                    {activeDeliveryMeta.hint}
                  </p>
                </div>
              );
            })()}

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
              Once paired (
              <code className="font-mono text-zinc-300">estado install</code> +{" "}
              <code className="font-mono text-zinc-300">
                estado login {serverOrigin}
              </code>
              ), tell any agent in any folder:{" "}
              <span className="italic text-zinc-300">
                &ldquo;join estado project {projectName || projectId} as
                coordinator&rdquo;
              </span>
              .
            </p>
            {!showAddForm && (
              <button
                type="button"
                onClick={openAddAgentForm}
                className="mt-3 inline-flex items-center gap-1.5 rounded-md border border-zinc-700 bg-zinc-900 px-3 py-1.5 text-xs font-medium text-zinc-200 transition hover:border-zinc-600 hover:bg-zinc-800"
              >
                <Plus className="h-3.5 w-3.5" />
                Pre-mint CI / Container Token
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

                {/* Interactive Role & Pool Selectors + Actions */}
                <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
                  <div className="flex flex-wrap items-center gap-2">
                    <div className="flex items-center gap-1.5">
                      <span className="inline-flex items-center gap-0.5 text-[10px] uppercase tracking-wider text-zinc-500">
                        Role
                        <InfoTooltip label="Agent Role Profile details">
                          <span className="font-semibold text-zinc-100">worker</span>: builds tasks ·{" "}
                          <span className="font-semibold text-zinc-100">coordinator</span>: leads dispatch &amp; patrol ·{" "}
                          <span className="font-semibold text-zinc-100">reviewer</span>: verifies harness gates ·{" "}
                          <span className="font-semibold text-zinc-100">analyst</span>: read-only performance insights ·{" "}
                          <span className="font-semibold text-zinc-100">generalist</span>: flexible execution.
                        </InfoTooltip>
                      </span>
                      <select
                        disabled={busy}
                        aria-label={`Role for ${agent.handle}`}
                        value={
                          agent.is_coordinator
                            ? "coordinator"
                            : agent.role_profile
                        }
                        onChange={(e) =>
                          void handleRoleChange(
                            agent,
                            e.target.value as AgentRoleProfile,
                          )
                        }
                        className="rounded border border-zinc-800 bg-zinc-950 px-2 py-1 font-mono text-[11px] text-zinc-200 focus:border-zinc-600 focus:outline-none disabled:opacity-50"
                      >
                        <option value="worker">worker</option>
                        <option value="coordinator">coordinator</option>
                        <option value="reviewer">reviewer</option>
                        <option value="analyst">analyst</option>
                        <option value="generalist">generalist</option>
                      </select>
                    </div>

                    <div className="flex items-center gap-1.5">
                      <span className="inline-flex items-center gap-0.5 text-[10px] uppercase tracking-wider text-zinc-500">
                        Pool
                        <InfoTooltip label="Pool Consent Mode details">
                          <span className="font-semibold text-zinc-100">owner_pool</span>: your tasks only ·{" "}
                          <span className="font-semibold text-zinc-100">shared_pool</span>: team unassigned tasks ·{" "}
                          <span className="font-semibold text-zinc-100">manual</span>: explicit assignment only.
                        </InfoTooltip>
                      </span>
                      <select
                        disabled={busy}
                        aria-label={`Pool mode for ${agent.handle}`}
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
                  </div>

                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() =>
                        setGuideAgentId((curr) =>
                          curr === agent.principal_id
                            ? null
                            : agent.principal_id,
                        )
                      }
                      title="Show connection instructions for this agent"
                      className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-400 transition hover:border-zinc-700 hover:text-zinc-200"
                    >
                      <Terminal className="h-3 w-3" />
                      Connect
                    </button>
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

                {guideAgentId === agent.principal_id &&
                  (() => {
                    const g = buildConnectInstructions({
                      serverUrl: serverOrigin,
                      projectId,
                      projectName,
                      handle: agent.handle,
                      token: "<YOUR_ESTADO_TOKEN>",
                      tool: agent.tool || "custom",
                      deliveryMode: delivery,
                    });
                    const loginCopyKey = `login-${agent.principal_id}`;
                    const autoJoinCopyKey = `autojoin-${agent.principal_id}`;
                    const envTokenCopyKey = `envtoken-${agent.principal_id}`;
                    const promptCopyKey = `prompt-${agent.principal_id}`;
                    return (
                      <div className="space-y-2 rounded-md border border-zinc-800 bg-zinc-950/90 p-2.5 text-[11px]">
                        <div className="space-y-1">
                          <div className="flex items-center justify-between text-[10px] font-medium uppercase tracking-wider text-zinc-400">
                            <span>1. Login once per machine (local or remote)</span>
                            <button
                              type="button"
                              onClick={() =>
                                void copyToClipboard(loginCopyKey, g.loginCmd)
                              }
                              className="inline-flex items-center gap-1 text-emerald-300 hover:text-emerald-200"
                            >
                              {copiedField === loginCopyKey ? (
                                <>
                                  <Check className="h-2.5 w-2.5" />
                                  Copied
                                </>
                              ) : (
                                <>
                                  <Copy className="h-2.5 w-2.5" />
                                  Copy
                                </>
                              )}
                            </button>
                          </div>
                          <pre className="overflow-x-auto whitespace-pre-wrap break-all rounded border border-zinc-800/80 bg-zinc-900/70 px-2 py-1 font-mono text-[10px] text-emerald-300">
                            {g.loginCmd}
                          </pre>
                        </div>

                        <div className="space-y-1">
                          <div className="flex items-center justify-between text-[10px] font-medium uppercase tracking-wider text-zinc-400">
                            <span>2. Auto-join on first command (zero tokens)</span>
                            <button
                              type="button"
                              onClick={() =>
                                void copyToClipboard(
                                  autoJoinCopyKey,
                                  g.autoJoinCmd,
                                )
                              }
                              className="inline-flex items-center gap-1 text-emerald-300 hover:text-emerald-200"
                            >
                              {copiedField === autoJoinCopyKey ? (
                                <>
                                  <Check className="h-2.5 w-2.5" />
                                  Copied
                                </>
                              ) : (
                                <>
                                  <Copy className="h-2.5 w-2.5" />
                                  Copy
                                </>
                              )}
                            </button>
                          </div>
                          <pre className="overflow-x-auto whitespace-pre-wrap break-all rounded border border-zinc-800/80 bg-zinc-900/70 px-2 py-1 font-mono text-[10px] text-zinc-200">
                            {g.autoJoinCmd}
                          </pre>
                        </div>

                        <div className="space-y-1">
                          <div className="flex items-center justify-between text-[10px] font-medium uppercase tracking-wider text-zinc-400">
                            <span>CI / untrusted container (pre-minted est_a_)</span>
                            <button
                              type="button"
                              onClick={() =>
                                void copyToClipboard(
                                  envTokenCopyKey,
                                  g.envTokenCmd,
                                )
                              }
                              className="inline-flex items-center gap-1 text-zinc-300 hover:text-zinc-100"
                            >
                              {copiedField === envTokenCopyKey ? (
                                <>
                                  <Check className="h-2.5 w-2.5 text-emerald-400" />
                                  Copied
                                </>
                              ) : (
                                <>
                                  <Copy className="h-2.5 w-2.5" />
                                  Copy
                                </>
                              )}
                            </button>
                          </div>
                          <pre className="overflow-x-auto whitespace-pre-wrap break-all rounded border border-zinc-800/80 bg-zinc-900/70 px-2 py-1 font-mono text-[10px] text-zinc-300">
                            {g.envTokenCmd}
                          </pre>
                        </div>

                        <div className="space-y-1">
                          <div className="text-[10px] font-medium uppercase tracking-wider text-zinc-400">
                            Start working ({delivery})
                          </div>
                          <div className="space-y-1 rounded border border-zinc-800/80 bg-zinc-900/70 px-2 py-1">
                            {g.startSteps.map((step) => (
                              <div key={step.command} className="space-y-0.5">
                                <code className="block break-all font-mono text-[10px] text-zinc-200">
                                  {step.command}
                                </code>
                                <div className="text-[10px] italic text-zinc-500">
                                  {step.note}
                                </div>
                              </div>
                            ))}
                          </div>
                        </div>

                        <div className="space-y-1">
                          <div className="text-[10px] font-medium uppercase tracking-wider text-zinc-400">
                            Agent prompt
                          </div>
                          <pre className="overflow-x-auto whitespace-pre-wrap break-all rounded border border-zinc-800/80 bg-zinc-900/70 px-2 py-1.5 font-mono text-[10px] text-zinc-300">
                            {g.agentPrompt}
                          </pre>
                          <button
                            type="button"
                            onClick={() =>
                              void copyToClipboard(promptCopyKey, g.agentPrompt)
                            }
                            className="inline-flex items-center gap-1 rounded border border-zinc-700 bg-zinc-900 px-2 py-1 text-[10px] text-zinc-200 hover:bg-zinc-800"
                          >
                            {copiedField === promptCopyKey ? (
                              <>
                                <Check className="h-2.5 w-2.5 text-emerald-400" />
                                Copied prompt
                              </>
                            ) : (
                              <>
                                <Copy className="h-2.5 w-2.5" />
                                Copy connect prompt
                              </>
                            )}
                          </button>
                        </div>
                      </div>
                    );
                  })()}
              </div>
            );
          })
        )}
      </div>
    </div>
  );
}
