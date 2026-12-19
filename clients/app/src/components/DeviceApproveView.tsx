import { useCallback, useEffect, useState } from "react";
import {
  AlertTriangle,
  ArrowRight,
  CheckCircle2,
  Clock,
  Laptop,
  Loader2,
  ShieldAlert,
  ShieldCheck,
  Terminal,
  XCircle,
} from "lucide-react";
import type { EstadoTransport } from "../transport/types";
import type {
  AgentRoleProfile,
  DeviceCodeInfo,
  PoolMode,
  Principal,
  SpawnerPolicy,
} from "../types/estado";

interface DeviceApproveViewProps {
  transport: EstadoTransport;
  currentPrincipal: Principal;
  onGoToWorkspace: () => void;
}

const ALL_ROLES: Array<{
  value: AgentRoleProfile;
  label: string;
  hint: string;
}> = [
  { value: "worker", label: "worker", hint: "Executes tasks and posts updates" },
  { value: "reviewer", label: "reviewer", hint: "Performs independent reviews" },
  {
    value: "coordinator",
    label: "coordinator",
    hint: "Triage & patrol coordination",
  },
  { value: "generalist", label: "generalist", hint: "Flexible task execution" },
  { value: "analyst", label: "analyst", hint: "Read-only performance audits" },
];

const ALL_POOLS: Array<{ value: PoolMode; label: string; hint: string }> = [
  {
    value: "owner_pool",
    label: "owner_pool",
    hint: "Only your tasks & unassigned tasks you created",
  },
  { value: "manual", label: "manual", hint: "Explicitly assigned tasks only" },
  {
    value: "shared_pool",
    label: "shared_pool",
    hint: "Any unassigned project task",
  },
];

const DEFAULT_SPAWNER_POLICY: SpawnerPolicy = {
  allowed_roles: ["worker", "coordinator", "reviewer", "analyst", "generalist"],
  allowed_pools: ["owner_pool", "manual"],
  max_session_ttl_secs: 43_200,
  max_active_sessions: 10,
};

function formatExpiresIn(expiresAtMs: number): string {
  const diffSecs = Math.floor((expiresAtMs - Date.now()) / 1000);
  if (diffSecs <= 0) return "expired";
  const mins = Math.floor(diffSecs / 60);
  const secs = diffSecs % 60;
  if (mins > 0) return `${mins}m ${secs}s remaining`;
  return `${secs}s remaining`;
}

function formatTtlHours(secs: number): string {
  if (secs % 3600 === 0) return `${secs / 3600}h`;
  if (secs >= 3600) return `${(secs / 3600).toFixed(1)}h`;
  return `${Math.max(1, Math.round(secs / 60))}m`;
}

export function DeviceApproveView({
  transport,
  currentPrincipal,
  onGoToWorkspace,
}: DeviceApproveViewProps) {
  const initialQueryCode =
    typeof window !== "undefined"
      ? (new URLSearchParams(window.location.search).get("code") ?? "").trim()
      : "";

  const [codeInput, setCodeInput] = useState(initialQueryCode);
  const [info, setInfo] = useState<DeviceCodeInfo | null>(null);
  const [policyDraft, setPolicyDraft] = useState<SpawnerPolicy>(
    DEFAULT_SPAWNER_POLICY,
  );
  const [loading, setLoading] = useState(Boolean(initialQueryCode));
  const [submitting, setSubmitting] = useState<"approve" | "deny" | null>(null);
  const [decision, setDecision] = useState<"approved" | "denied" | null>(null);
  const [error, setError] = useState<string | null>(null);

  const loadCodeInfo = useCallback(
    async (rawCode: string) => {
      const clean = rawCode.trim();
      if (!clean) {
        setError("Enter the verification code shown in your terminal.");
        return;
      }
      if (!transport.getDeviceCodeInfo) {
        setError("Device authorization is not supported by this transport.");
        return;
      }
      setLoading(true);
      setError(null);
      setDecision(null);
      try {
        const res = await transport.getDeviceCodeInfo(clean);
        setInfo(res);
        setCodeInput(res.user_code);
        if (res.grant_kind === "agent_spawner") {
          setPolicyDraft(
            res.policy
              ? {
                  allowed_roles: [...res.policy.allowed_roles],
                  allowed_pools: [...res.policy.allowed_pools],
                  max_session_ttl_secs: res.policy.max_session_ttl_secs,
                  max_active_sessions: res.policy.max_active_sessions,
                }
              : {
                  ...DEFAULT_SPAWNER_POLICY,
                  allowed_roles: [...DEFAULT_SPAWNER_POLICY.allowed_roles],
                  allowed_pools: [...DEFAULT_SPAWNER_POLICY.allowed_pools],
                },
          );
        }
      } catch (err) {
        setInfo(null);
        setError(
          err instanceof Error
            ? err.message
            : "Could not find or load that device code.",
        );
      } finally {
        setLoading(false);
      }
    },
    [transport],
  );

  useEffect(() => {
    if (initialQueryCode) {
      void loadCodeInfo(initialQueryCode);
    }
  }, [initialQueryCode, loadCodeInfo]);

  const handleLookupSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    void loadCodeInfo(codeInput);
  };

  const toggleRole = (role: AgentRoleProfile) => {
    setPolicyDraft((prev) => {
      const exists = prev.allowed_roles.includes(role);
      const next = exists
        ? prev.allowed_roles.filter((r) => r !== role)
        : [...prev.allowed_roles, role];
      return { ...prev, allowed_roles: next };
    });
  };

  const togglePool = (pool: PoolMode) => {
    setPolicyDraft((prev) => {
      const exists = prev.allowed_pools.includes(pool);
      const next = exists
        ? prev.allowed_pools.filter((p) => p !== pool)
        : [...prev.allowed_pools, pool];
      return { ...prev, allowed_pools: next };
    });
  };

  const handleDecision = async (approve: boolean) => {
    if (!info || !transport.approveDeviceCode) return;
    if (
      approve &&
      info.grant_kind === "agent_spawner" &&
      (policyDraft.allowed_roles.length === 0 ||
        policyDraft.allowed_pools.length === 0)
    ) {
      setError("Select at least one allowed role and one allowed pool.");
      return;
    }

    setSubmitting(approve ? "approve" : "deny");
    setError(null);
    try {
      await transport.approveDeviceCode({
        user_code: info.user_code,
        approve,
        policy:
          approve && info.grant_kind === "agent_spawner"
            ? policyDraft
            : undefined,
      });
      setDecision(approve ? "approved" : "denied");
    } catch (err) {
      setError(
        err instanceof Error
          ? err.message
          : approve
            ? "Failed to approve device request."
            : "Failed to deny device request.",
      );
    } finally {
      setSubmitting(null);
    }
  };

  const isExpired =
    info !== null &&
    (info.status === "expired" || info.expires_at_ms <= Date.now());
  const isActionable =
    info !== null && info.status === "pending" && !isExpired && !decision;

  return (
    <div className="flex h-full min-h-screen w-full items-center justify-center overflow-y-auto bg-zinc-950 px-4 py-10 text-zinc-100">
      <div className="w-full max-w-lg space-y-5">
        {/* Header */}
        <div className="space-y-2 text-center">
          <div className="mx-auto flex h-11 w-11 items-center justify-center rounded-xl border border-zinc-800 bg-zinc-900">
            <Terminal className="h-5 w-5 text-emerald-400" />
          </div>
          <h1 className="text-lg font-semibold tracking-tight text-zinc-100">
            CLI Device Authorization
          </h1>
          <p className="text-xs text-zinc-400">
            Signed in as{" "}
            <span className="font-mono text-zinc-200">
              @{currentPrincipal.handle}
            </span>
          </p>
        </div>

        {/* Main Card */}
        <div className="rounded-xl border border-zinc-800/90 bg-zinc-900/50 p-5 shadow-2xl shadow-black/40 space-y-4">
          {error && (
            <div className="flex items-start gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
              <AlertTriangle className="mt-0.5 h-3.5 w-3.5 shrink-0 text-rose-400" />
              <span>{error}</span>
            </div>
          )}

          {/* Decision Result State */}
          {decision === "approved" && (
            <div className="space-y-4 py-2 text-center">
              <div className="mx-auto flex h-12 w-12 items-center justify-center rounded-full border border-emerald-500/40 bg-emerald-500/15">
                <CheckCircle2 className="h-6 w-6 text-emerald-400" />
              </div>
              <div className="space-y-1">
                <h2 className="text-sm font-semibold text-emerald-200">
                  Approved — you can close this tab and return to your terminal.
                </h2>
                {info && (
                  <p className="text-xs text-zinc-400">
                    Code{" "}
                    <span className="font-mono text-zinc-200">
                      {info.user_code}
                    </span>{" "}
                    for{" "}
                    <span className="font-mono text-zinc-200">
                      {info.client_name}
                    </span>{" "}
                    has been authorized.
                  </p>
                )}
              </div>
              <button
                type="button"
                onClick={onGoToWorkspace}
                className="inline-flex items-center justify-center gap-1.5 rounded-lg bg-zinc-100 px-4 py-2 text-xs font-medium text-zinc-950 transition hover:bg-white"
              >
                Go to Workspace
                <ArrowRight className="h-3.5 w-3.5" />
              </button>
            </div>
          )}

          {decision === "denied" && (
            <div className="space-y-4 py-2 text-center">
              <div className="mx-auto flex h-12 w-12 items-center justify-center rounded-full border border-rose-500/40 bg-rose-500/15">
                <XCircle className="h-6 w-6 text-rose-400" />
              </div>
              <div className="space-y-1">
                <h2 className="text-sm font-semibold text-rose-200">
                  Request Denied
                </h2>
                <p className="text-xs text-zinc-400">
                  No credentials were issued. You can close this tab or return
                  to your workspace.
                </p>
              </div>
              <button
                type="button"
                onClick={onGoToWorkspace}
                className="inline-flex items-center justify-center gap-1.5 rounded-lg border border-zinc-700 bg-zinc-900 px-4 py-2 text-xs font-medium text-zinc-200 transition hover:bg-zinc-800"
              >
                Go to Workspace
                <ArrowRight className="h-3.5 w-3.5" />
              </button>
            </div>
          )}

          {/* Code Lookup Form (when no info loaded yet or user wants to enter a code) */}
          {!decision && !info && !loading && (
            <form onSubmit={handleLookupSubmit} className="space-y-3">
              <div className="space-y-1">
                <label className="text-xs font-medium text-zinc-300">
                  Verification Code
                </label>
                <p className="text-[11px] text-zinc-500">
                  Enter the code printed by{" "}
                  <code className="rounded bg-zinc-950 px-1 py-0.5 font-mono text-[10px] text-emerald-300">
                    estado login
                  </code>{" "}
                  in your terminal.
                </p>
                <input
                  type="text"
                  required
                  value={codeInput}
                  onChange={(e) => setCodeInput(e.target.value.toUpperCase())}
                  placeholder="XXXX-XXXX"
                  className="mt-1 w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-center font-mono text-sm tracking-widest text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
              </div>
              <div className="flex items-center gap-2">
                <button
                  type="submit"
                  disabled={!codeInput.trim()}
                  className="flex-1 rounded-lg bg-zinc-100 px-3.5 py-2 text-xs font-medium text-zinc-950 transition hover:bg-white disabled:opacity-50"
                >
                  Continue
                </button>
                <button
                  type="button"
                  onClick={onGoToWorkspace}
                  className="rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-xs text-zinc-400 transition hover:border-zinc-700 hover:text-zinc-200"
                >
                  Cancel
                </button>
              </div>
            </form>
          )}

          {/* Loading State */}
          {loading && !decision && (
            <div className="flex items-center justify-center gap-2 py-8 text-xs text-zinc-400">
              <Loader2 className="h-4 w-4 animate-spin text-emerald-400" />
              <span>Verifying device code...</span>
            </div>
          )}

          {/* Loaded Device Info Approval Card */}
          {!decision && !loading && info && (
            <div className="space-y-4">
              {/* Grant Kind Security Badge */}
              {info.grant_kind === "agent_spawner" ? (
                <div className="flex items-center gap-2 rounded-lg border border-emerald-500/40 bg-gradient-to-r from-emerald-500/15 to-sky-500/15 px-3 py-2">
                  <ShieldCheck className="h-4 w-4 shrink-0 text-emerald-400" />
                  <span className="text-xs font-semibold text-emerald-200">
                    Machine Agent Spawner (est_e_) — No Human Privileges
                  </span>
                </div>
              ) : info.grant_kind === "human_step_up" ? (
                <div className="flex items-center gap-2 rounded-lg border border-amber-500/45 bg-amber-500/15 px-3 py-2">
                  <ShieldAlert className="h-4 w-4 shrink-0 text-amber-400" />
                  <span className="text-xs font-semibold text-amber-200">
                    One-Time Human Action (5-min est_u_)
                  </span>
                </div>
              ) : info.grant_kind === "human_tui_session" ? (
                <div className="flex items-center gap-2 rounded-lg border border-amber-500/45 bg-amber-500/15 px-3 py-2">
                  <ShieldAlert className="h-4 w-4 shrink-0 text-amber-400" />
                  <span className="text-xs font-semibold text-amber-200">
                    Interactive TUI Session (8h idle / 24h max est_u_ — RAM only)
                  </span>
                </div>
              ) : (
                <div className="flex items-center gap-2 rounded-lg border border-indigo-500/40 bg-indigo-500/15 px-3 py-2">
                  <Laptop className="h-4 w-4 shrink-0 text-indigo-400" />
                  <span className="text-xs font-semibold text-indigo-200">
                    Device Sign-In ({info.grant_kind})
                  </span>
                </div>
              )}

              {/* Code & Client Summary */}
              <div className="flex flex-wrap items-center justify-between gap-2 rounded-lg border border-zinc-800 bg-zinc-950/80 px-3.5 py-2.5">
                <div>
                  <div className="text-[10px] uppercase tracking-wider text-zinc-500">
                    Verification Code
                  </div>
                  <div className="font-mono text-base font-semibold tracking-widest text-zinc-100">
                    {info.user_code}
                  </div>
                </div>
                <div className="text-right">
                  <div className="flex items-center justify-end gap-1.5 text-xs text-zinc-200">
                    <Laptop className="h-3.5 w-3.5 text-zinc-400" />
                    <span className="font-mono">{info.client_name}</span>
                  </div>
                  <div className="mt-0.5 flex items-center justify-end gap-1 text-[10px] text-zinc-500">
                    <Clock className="h-2.5 w-2.5" />
                    <span>
                      {isExpired
                        ? "Expired"
                        : info.status !== "pending"
                          ? `Status: ${info.status}`
                          : formatExpiresIn(info.expires_at_ms)}
                    </span>
                  </div>
                </div>
              </div>

              {/* Grant-specific details */}
              {info.grant_kind === "agent_spawner" && (
                <>
                  <p className="rounded-lg border border-zinc-800/80 bg-zinc-950/50 px-3 py-2.5 text-xs leading-relaxed text-zinc-300">
                    Allows CLI on{" "}
                    <span className="font-mono font-medium text-sky-300">
                      {info.client_name}
                    </span>{" "}
                    to auto-join coding agents (
                    <span className="font-mono text-emerald-300">est_a_</span>)
                    for your projects. Cannot approve human gates, read
                    quarantine, or act as admin.
                  </p>

                  {/* Editable Policy Caps */}
                  <div className="space-y-3 rounded-lg border border-zinc-800/90 bg-zinc-950/60 p-3.5">
                    <div className="flex items-center justify-between">
                      <span className="text-[11px] font-medium uppercase tracking-wider text-zinc-400">
                        Spawner Policy Caps
                      </span>
                      <span className="font-mono text-[10px] text-zinc-500">
                        TTL ≤ {formatTtlHours(policyDraft.max_session_ttl_secs)}{" "}
                        · max {policyDraft.max_active_sessions} sessions
                      </span>
                    </div>

                    {/* Allowed Roles */}
                    <div className="space-y-1.5">
                      <div className="text-[11px] font-medium text-zinc-300">
                        Allowed Agent Roles
                      </div>
                      <div className="grid grid-cols-2 gap-1.5 sm:grid-cols-3">
                        {ALL_ROLES.map((role) => {
                          const checked = policyDraft.allowed_roles.includes(
                            role.value,
                          );
                          return (
                            <label
                              key={role.value}
                              title={role.hint}
                              className={`flex cursor-pointer items-center gap-2 rounded-md border px-2.5 py-1.5 text-xs transition ${
                                checked
                                  ? "border-emerald-500/40 bg-emerald-500/10 text-emerald-200"
                                  : "border-zinc-800 bg-zinc-950 text-zinc-400 hover:border-zinc-700"
                              }`}
                            >
                              <input
                                type="checkbox"
                                checked={checked}
                                disabled={!isActionable || submitting !== null}
                                onChange={() => toggleRole(role.value)}
                                className="h-3.5 w-3.5 rounded border-zinc-700 bg-zinc-950 accent-emerald-400"
                              />
                              <span className="font-mono text-[11px]">
                                {role.label}
                              </span>
                            </label>
                          );
                        })}
                      </div>
                    </div>

                    {/* Allowed Pools */}
                    <div className="space-y-1.5">
                      <div className="text-[11px] font-medium text-zinc-300">
                        Allowed Dispatch Pools
                      </div>
                      <div className="grid grid-cols-1 gap-1.5 sm:grid-cols-3">
                        {ALL_POOLS.map((pool) => {
                          const checked = policyDraft.allowed_pools.includes(
                            pool.value,
                          );
                          return (
                            <label
                              key={pool.value}
                              title={pool.hint}
                              className={`flex cursor-pointer items-center gap-2 rounded-md border px-2.5 py-1.5 text-xs transition ${
                                checked
                                  ? "border-sky-500/40 bg-sky-500/10 text-sky-200"
                                  : "border-zinc-800 bg-zinc-950 text-zinc-400 hover:border-zinc-700"
                              }`}
                            >
                              <input
                                type="checkbox"
                                checked={checked}
                                disabled={!isActionable || submitting !== null}
                                onChange={() => togglePool(pool.value)}
                                className="h-3.5 w-3.5 rounded border-zinc-700 bg-zinc-950 accent-sky-400"
                              />
                              <span className="font-mono text-[11px]">
                                {pool.label}
                              </span>
                            </label>
                          );
                        })}
                      </div>
                    </div>
                  </div>
                </>
              )}

              {(info.grant_kind === "human_step_up" ||
                info.grant_kind === "human_tui_session") && (
                <div className="space-y-2.5 rounded-lg border border-amber-500/35 bg-amber-500/[0.07] p-3.5">
                  <div className="text-[11px] font-medium uppercase tracking-wider text-amber-300">
                    {info.grant_kind === "human_tui_session"
                      ? "Interactive TUI Session Request"
                      : "Requested Privileged Action"}
                  </div>
                  <div className="rounded-md border border-amber-500/30 bg-zinc-950/90 px-3 py-2 font-mono text-xs font-medium text-amber-100">
                    {info.action_hint ||
                      (info.grant_kind === "human_tui_session"
                        ? "Interactive estado tui human session"
                        : "Temporary human CLI elevation")}
                  </div>
                  <p className="text-[11px] leading-relaxed text-amber-200/80">
                    {info.grant_kind === "human_tui_session" ? (
                      <>
                        Approving grants an interactive{" "}
                        <span className="font-mono text-amber-100">est_u_</span>{" "}
                        session (8h sliding idle / 24h max) held in{" "}
                        <span className="font-mono text-amber-100">
                          estado tui
                        </span>{" "}
                        process memory only (never saved to disk; vanishes when
                        you exit). Only approve if you just triggered this in
                        your terminal.
                      </>
                    ) : (
                      <>
                        Approving grants a short-lived 5-minute{" "}
                        <span className="font-mono text-amber-100">est_u_</span>{" "}
                        credential held in CLI process memory only (never saved
                        to disk). Only approve if you just triggered this
                        command in your terminal.
                      </>
                    )}
                  </p>
                </div>
              )}

              {/* Non-pending / Expired Notice */}
              {!isActionable && (
                <div className="space-y-3 rounded-lg border border-zinc-800 bg-zinc-950/70 p-3 text-center">
                  <p className="text-xs text-zinc-400">
                    {isExpired
                      ? "This verification code has expired. Re-run the CLI command to generate a fresh code."
                      : `This request is already ${info.status}.`}
                  </p>
                  <div className="flex items-center justify-center gap-2">
                    <button
                      type="button"
                      onClick={() => {
                        setInfo(null);
                        setCodeInput("");
                        setError(null);
                      }}
                      className="rounded-md border border-zinc-700 bg-zinc-900 px-3 py-1.5 text-xs text-zinc-200 hover:bg-zinc-800"
                    >
                      Enter Another Code
                    </button>
                    <button
                      type="button"
                      onClick={onGoToWorkspace}
                      className="inline-flex items-center gap-1 rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white"
                    >
                      Go to Workspace
                      <ArrowRight className="h-3 w-3" />
                    </button>
                  </div>
                </div>
              )}

              {/* Approve / Deny Action Row */}
              {isActionable && (
                <div className="flex flex-col-reverse gap-2 pt-1 sm:flex-row sm:items-center sm:justify-between">
                  <button
                    type="button"
                    disabled={submitting !== null}
                    onClick={() => void handleDecision(false)}
                    className="inline-flex items-center justify-center gap-1.5 rounded-lg border border-rose-500/35 bg-rose-500/10 px-4 py-2 text-xs font-medium text-rose-200 transition hover:bg-rose-500/20 disabled:opacity-50"
                  >
                    <XCircle className="h-3.5 w-3.5" />
                    {submitting === "deny" ? "Denying..." : "Deny"}
                  </button>
                  <button
                    type="button"
                    disabled={
                      submitting !== null ||
                      (info.grant_kind === "agent_spawner" &&
                        (policyDraft.allowed_roles.length === 0 ||
                          policyDraft.allowed_pools.length === 0))
                    }
                    onClick={() => void handleDecision(true)}
                    className={`inline-flex flex-1 items-center justify-center gap-1.5 rounded-lg px-4 py-2 text-xs font-semibold transition disabled:opacity-50 ${
                      info.grant_kind === "human_step_up" ||
                      info.grant_kind === "human_tui_session"
                        ? "bg-amber-400 text-zinc-950 hover:bg-amber-300"
                        : "bg-emerald-500 text-zinc-950 hover:bg-emerald-400"
                    }`}
                  >
                    {submitting === "approve" ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <CheckCircle2 className="h-3.5 w-3.5" />
                    )}
                    {submitting === "approve"
                      ? "Approving..."
                      : info.grant_kind === "human_step_up"
                        ? "Approve One-Time Action"
                        : info.grant_kind === "human_tui_session"
                          ? "Approve TUI Session"
                          : "Approve Machine"}
                  </button>
                </div>
              )}
            </div>
          )}
        </div>

        {/* Footer workspace link */}
        {!decision && (
          <div className="text-center">
            <button
              type="button"
              onClick={onGoToWorkspace}
              className="text-[11px] text-zinc-500 transition hover:text-zinc-300"
            >
              Return to Estado Workspace
            </button>
          </div>
        )}
      </div>
    </div>
  );
}
