import { useCallback, useEffect, useState } from "react";
import {
  AlertTriangle,
  BarChart3,
  Check,
  CheckCircle2,
  Copy,
  KeyRound,
  Link2,
  Lock,
  Play,
  Plus,
  ShieldCheck,
  Sparkles,
  Trash2,
  UserPlus,
  Users,
} from "lucide-react";
import { formatRelativeTime } from "../lib/workflow";
import type { EstadoTransport } from "../transport/types";
import type {
  AgentRosterEntry,
  CreateInviteResponse,
  CredentialRecord,
  HarnessPresetEntry,
  HarnessRule,
  Principal,
  Project,
  ProjectHarnessResponse,
  ProjectMembership,
  ProjectRole,
  ServerRole,
} from "../types/estado";

type SettingsSection = "harness" | "members" | "credentials" | "analyst";

interface SettingsViewProps {
  transport: EstadoTransport;
  project: Project;
  currentPrincipal: Principal;
  agents: AgentRosterEntry[];
  insightsCount: number;
  onRefresh: () => Promise<void>;
  onOpenInsights: () => void;
}

function summarizeGate(rule: HarnessRule): string {
  const g = rule.gate;
  switch (g.kind) {
    case "deterministic_check":
      return [
        g.commands.length > 0 ? g.commands.join(", ") : null,
        g.require_github_ci ? "GitHub CI required" : null,
      ]
        .filter(Boolean)
        .join(" · ");
    case "independent_review":
      return `${g.independence}${g.require_subagent_ro ? " · subagent_ro" : ""}`;
    case "specialist_pipeline":
      return `${g.specialists.join(", ")}${g.spawn_fix_subtasks ? " · auto-spawn fixes" : ""}`;
    case "human_approval":
      return `${g.min_approvals} approval(s)${g.require_project_admin ? " · project_admin" : ""}`;
    case "pr_merge":
      return `trigger: ${g.trigger}${g.require_small_pr ? " · small PR" : ""}`;
  }
}

export function SettingsView({
  transport,
  project,
  currentPrincipal,
  agents,
  insightsCount,
  onRefresh,
  onOpenInsights,
}: SettingsViewProps) {
  const [section, setSection] = useState<SettingsSection>("harness");
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Harness state
  const [presets, setPresets] = useState<HarnessPresetEntry[]>([]);
  const [harness, setHarness] = useState<ProjectHarnessResponse | null>(null);
  const [yamlDraft, setYamlDraft] = useState("");
  const [harnessLoading, setHarnessLoading] = useState(false);
  const [harnessBusy, setHarnessBusy] = useState(false);

  // Members & Invites state
  const [members, setMembers] = useState<ProjectMembership[]>([]);
  const [membersLoading, setMembersLoading] = useState(false);
  const [memberBusyId, setMemberBusyId] = useState<string | null>(null);
  const [inviteServerRole, setInviteServerRole] = useState<ServerRole>("user");
  const [inviteProjectRole, setInviteProjectRole] =
    useState<ProjectRole>("member");
  const [inviteHandle, setInviteHandle] = useState("");
  const [inviteBusy, setInviteBusy] = useState(false);
  const [createdInvite, setCreatedInvite] =
    useState<CreateInviteResponse | null>(null);

  // Credentials state
  const [credentials, setCredentials] = useState<CredentialRecord[]>([]);
  const [credsLoading, setCredsLoading] = useState(false);
  const [patName, setPatName] = useState("");
  const [patSubagentRo, setPatSubagentRo] = useState(false);
  const [patBindProject, setPatBindProject] = useState(true);
  const [mintBusy, setMintBusy] = useState(false);
  const [mintedToken, setMintedToken] = useState<{
    label: string;
    token: string;
  } | null>(null);
  const [revokeBusyId, setRevokeBusyId] = useState<string | null>(null);

  // Analyst state
  const [analystSlug, setAnalystSlug] = useState("analyst");
  const [analystTool, setAnalystTool] = useState("claude");
  const [analystBusy, setAnalystBusy] = useState<"join" | "run" | null>(null);
  const [analystToken, setAnalystToken] = useState<{
    handle: string;
    token: string;
  } | null>(null);
  const [analystRunResult, setAnalystRunResult] = useState<string | null>(null);

  // Copy feedback
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  const copyText = async (key: string, value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedKey(key);
      setTimeout(() => {
        setCopiedKey((curr) => (curr === key ? null : curr));
      }, 1800);
    } catch {
      // Clipboard API unavailable
    }
  };

  const loadHarness = useCallback(async () => {
    setHarnessLoading(true);
    setError(null);
    try {
      const [presetList, projHarness] = await Promise.all([
        transport.listHarnessPresets(),
        transport.getProjectHarness(project.id),
      ]);
      setPresets(presetList);
      setHarness(projHarness);
      const dbLayer = projHarness.layers.find((l) => l.layer === "project_db");
      const fallbackLayer = projHarness.layers[projHarness.layers.length - 1];
      setYamlDraft(
        dbLayer?.yaml_text ??
          fallbackLayer?.yaml_text ??
          presetList[0]?.yaml ??
          "",
      );
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to load harness settings",
      );
    } finally {
      setHarnessLoading(false);
    }
  }, [transport, project.id]);

  const loadMembers = useCallback(async () => {
    setMembersLoading(true);
    setError(null);
    try {
      const list = await transport.listMembers(project.id);
      setMembers(list);
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to load project members",
      );
    } finally {
      setMembersLoading(false);
    }
  }, [transport, project.id]);

  const loadCredentials = useCallback(async () => {
    setCredsLoading(true);
    setError(null);
    try {
      const list = await transport.listCredentials();
      setCredentials(list);
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to load credentials",
      );
    } finally {
      setCredsLoading(false);
    }
  }, [transport]);

  useEffect(() => {
    setError(null);
    setNotice(null);
    if (section === "harness") void loadHarness();
    if (section === "members") void loadMembers();
    if (section === "credentials") void loadCredentials();
  }, [section, project.id, loadHarness, loadMembers, loadCredentials]);

  const handleApplyPreset = async (preset: HarnessPresetEntry) => {
    setHarnessBusy(true);
    setError(null);
    setNotice(null);
    try {
      const res = await transport.putProjectHarness(
        project.id,
        "project_db",
        preset.yaml,
      );
      setYamlDraft(res.layer.yaml_text);
      setHarness((prev) => ({
        layers: [
          ...(prev?.layers.filter((l) => l.layer !== "project_db") ?? []),
          res.layer,
        ],
        compiled: res.compiled,
      }));
      setNotice(
        `Applied "${preset.id}" preset to project_db (${res.compiled.rules.length} active rule${res.compiled.rules.length === 1 ? "" : "s"}).`,
      );
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to apply harness preset",
      );
    } finally {
      setHarnessBusy(false);
    }
  };

  const handleSaveHarnessYaml = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!yamlDraft.trim()) return;
    setHarnessBusy(true);
    setError(null);
    setNotice(null);
    try {
      const res = await transport.putProjectHarness(
        project.id,
        "project_db",
        yamlDraft,
      );
      setHarness((prev) => ({
        layers: [
          ...(prev?.layers.filter((l) => l.layer !== "project_db") ?? []),
          res.layer,
        ],
        compiled: res.compiled,
      }));
      setNotice(
        `Saved project_db harness policy (${res.compiled.rules.length} active rule${res.compiled.rules.length === 1 ? "" : "s"}).`,
      );
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to save harness YAML",
      );
    } finally {
      setHarnessBusy(false);
    }
  };

  const handleRoleChange = async (principalId: string, role: ProjectRole) => {
    setMemberBusyId(principalId);
    setError(null);
    setNotice(null);
    try {
      await transport.upsertMember(project.id, principalId, role);
      await loadMembers();
      setNotice(`Updated member ${principalId} role to ${role}.`);
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to update member role",
      );
    } finally {
      setMemberBusyId(null);
    }
  };

  const handleRemoveMember = async (principalId: string) => {
    setMemberBusyId(principalId);
    setError(null);
    setNotice(null);
    try {
      const res = await transport.removeMember(project.id, principalId);
      await loadMembers();
      setNotice(
        `Removed member ${principalId}${res.closed_streams > 0 ? ` (closed ${res.closed_streams} live SSE stream${res.closed_streams === 1 ? "" : "s"})` : ""}.`,
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to remove member");
    } finally {
      setMemberBusyId(null);
    }
  };

  const handleCreateInvite = async (e: React.FormEvent) => {
    e.preventDefault();
    setInviteBusy(true);
    setError(null);
    setNotice(null);
    try {
      const res = await transport.createInvite({
        server_role: inviteServerRole,
        project_id: project.id,
        project_role: inviteProjectRole,
        suggested_handle: inviteHandle.trim() || undefined,
      });
      setCreatedInvite(res);
      setInviteHandle("");
      setNotice("Invite link created — copy and share it with your teammate.");
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to create invite");
    } finally {
      setInviteBusy(false);
    }
  };

  const handleMintPat = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!patName.trim()) return;
    setMintBusy(true);
    setError(null);
    setNotice(null);
    try {
      const res = await transport.mintAgentPat({
        name: patName.trim(),
        project_id: patBindProject ? project.id : undefined,
        subagent_ro: patSubagentRo,
      });
      setMintedToken({ label: res.credential.name, token: res.token });
      setPatName("");
      await loadCredentials();
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to mint agent token",
      );
    } finally {
      setMintBusy(false);
    }
  };

  const handleRevokeCredential = async (cred: CredentialRecord) => {
    setRevokeBusyId(cred.id);
    setError(null);
    setNotice(null);
    try {
      const res = await transport.revokeCredential(cred.id);
      await loadCredentials();
      setNotice(
        `Revoked "${cred.name}" (${cred.token_prefix}…) — instant SSE teardown closed ${res.closed_streams} live stream${res.closed_streams === 1 ? "" : "s"}.`,
      );
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to revoke credential",
      );
    } finally {
      setRevokeBusyId(null);
    }
  };

  const handleJoinAnalyst = async (e: React.FormEvent) => {
    e.preventDefault();
    setAnalystBusy("join");
    setError(null);
    setNotice(null);
    try {
      const res = await transport.joinAnalyst(project.id, {
        slug: analystSlug.trim() || "analyst",
        tool: analystTool.trim() || "claude",
      });
      setAnalystToken({
        handle: res.agent.handle,
        token: res.token,
      });
      setNotice(
        `Attached read-only analyst agent @${res.agent.handle} (cannot hold coordinator or write code tasks).`,
      );
      await onRefresh();
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to attach analyst agent",
      );
    } finally {
      setAnalystBusy(null);
    }
  };

  const handleRunAnalyst = async () => {
    setAnalystBusy("run");
    setError(null);
    setNotice(null);
    setAnalystRunResult(null);
    try {
      const res = await transport.runAnalyst(project.id, "manual");
      if (res.skipped) {
        setAnalystRunResult(
          `Analyst run skipped (${res.reason ?? "no new meaningful events"}).`,
        );
      } else {
        setAnalystRunResult(
          `Performance review completed (${res.meaningful_events ?? 0} meaningful events analyzed). The Insights tab is now available in the sidebar.`,
        );
      }
      await onRefresh();
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to run performance review",
      );
    } finally {
      setAnalystBusy(null);
    }
  };

  const activeAnalystAgents = agents.filter(
    (a) => a.role_profile === "analyst" && a.active,
  );
  const activeCredentials = credentials.filter((c) => !c.revoked_at_ms);
  const revokedCredentials = credentials.filter((c) => Boolean(c.revoked_at_ms));

  const subTabs: Array<{
    key: SettingsSection;
    label: string;
    icon: typeof ShieldCheck;
  }> = [
    { key: "harness", label: "Harness & Gates", icon: ShieldCheck },
    { key: "members", label: "Members & Invites", icon: Users },
    { key: "credentials", label: "Credentials & Tokens", icon: KeyRound },
    { key: "analyst", label: "Analyst & Insights", icon: BarChart3 },
  ];

  return (
    <div className="flex h-full min-h-0 w-full flex-col overflow-hidden md:flex-row">
      {/* Left Sub-Tabs Rail */}
      <aside className="flex shrink-0 flex-row gap-1 overflow-x-auto border-b border-zinc-800/80 bg-zinc-950/80 p-2.5 md:w-56 md:flex-col md:border-b-0 md:border-r">
        <div className="hidden px-2 pb-2 pt-1 md:block">
          <div className="text-xs font-semibold text-zinc-100">
            Project Settings
          </div>
          <div className="mt-0.5 truncate font-mono text-[10px] text-zinc-500">
            {project.name} · {project.slug}
          </div>
        </div>
        {subTabs.map((t) => {
          const Icon = t.icon;
          const active = section === t.key;
          return (
            <button
              key={t.key}
              type="button"
              onClick={() => setSection(t.key)}
              className={`flex shrink-0 items-center gap-2 rounded-md px-2.5 py-1.5 text-xs font-medium transition md:w-full ${
                active
                  ? "bg-zinc-800/90 text-zinc-100"
                  : "text-zinc-400 hover:bg-zinc-900 hover:text-zinc-200"
              }`}
            >
              <Icon
                className={`h-3.5 w-3.5 shrink-0 ${
                  t.key === "analyst" && active ? "text-indigo-400" : ""
                }`}
              />
              <span className="truncate">{t.label}</span>
            </button>
          );
        })}
      </aside>

      {/* Main Content Pane */}
      <div className="min-h-0 flex-1 overflow-y-auto p-5 space-y-5">
        {error && (
          <div className="flex items-center gap-2 rounded-lg border border-rose-500/30 bg-rose-500/10 px-3.5 py-2.5 text-xs text-rose-200">
            <AlertTriangle className="h-3.5 w-3.5 shrink-0" />
            <span>{error}</span>
          </div>
        )}
        {notice && (
          <div className="flex items-center gap-2 rounded-lg border border-emerald-500/30 bg-emerald-500/10 px-3.5 py-2.5 text-xs text-emerald-200">
            <CheckCircle2 className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
            <span>{notice}</span>
          </div>
        )}

        {/* 1. HARNESS & GATES */}
        {section === "harness" && (
          <div className="space-y-5">
            <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-800/80 pb-3">
              <div>
                <h1 className="text-sm font-medium text-zinc-100">
                  Harness &amp; Quality Gates
                </h1>
                <p className="mt-0.5 text-xs text-zinc-500">
                  Configure deterministic test, independent review, specialist
                  fan-out, and human sign-off gates for{" "}
                  <span className="font-mono text-zinc-300">{project.slug}</span>.
                </p>
              </div>
              {harness && (
                <div className="flex items-center gap-2 font-mono text-[10px] text-zinc-400">
                  <span className="rounded border border-zinc-800 bg-zinc-900 px-2 py-0.5">
                    max_retries={harness.compiled.max_gate_retries}
                  </span>
                  <span className="rounded border border-zinc-800 bg-zinc-900 px-2 py-0.5">
                    auto_complete={String(harness.compiled.auto_complete_on_pass)}
                  </span>
                </div>
              )}
            </div>

            {/* 1-Click Built-in Presets */}
            <section className="space-y-2.5">
              <div className="text-[11px] font-medium uppercase tracking-wider text-zinc-500">
                Built-in Presets (1-Click Apply)
              </div>
              {harnessLoading && presets.length === 0 ? (
                <div className="text-xs text-zinc-500">Loading presets...</div>
              ) : (
                <div className="grid gap-3 md:grid-cols-2">
                  {presets.map((preset) => (
                    <div
                      key={preset.id}
                      className="flex flex-col justify-between gap-3 rounded-lg border border-zinc-800/90 bg-zinc-900/35 p-3.5"
                    >
                      <div>
                        <div className="flex items-center justify-between gap-2">
                          <span className="font-mono text-xs font-semibold text-zinc-100">
                            {preset.id}
                          </span>
                          <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                            {preset.compiled.rules.length} gate
                            {preset.compiled.rules.length === 1 ? "" : "s"}
                          </span>
                        </div>
                        <p className="mt-1 text-[11px] leading-relaxed text-zinc-400">
                          {preset.description}
                        </p>
                      </div>
                      <div className="flex items-center justify-between gap-2 pt-1">
                        <button
                          type="button"
                          onClick={() => setYamlDraft(preset.yaml)}
                          className="text-[11px] text-zinc-400 hover:text-zinc-200"
                        >
                          Load in editor
                        </button>
                        <button
                          type="button"
                          disabled={harnessBusy}
                          onClick={() => void handleApplyPreset(preset)}
                          className="inline-flex items-center gap-1 rounded-md border border-indigo-500/40 bg-indigo-500/15 px-2.5 py-1 text-[11px] font-medium text-indigo-200 transition hover:bg-indigo-500/25 disabled:opacity-50"
                        >
                          <Sparkles className="h-3 w-3" />
                          Apply Preset
                        </button>
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </section>

            {/* Active Compiled Rules */}
            <section className="space-y-2.5">
              <div className="flex items-center justify-between">
                <span className="text-[11px] font-medium uppercase tracking-wider text-zinc-500">
                  Active Compiled Rules ({harness?.compiled.rules.length ?? 0})
                </span>
                {harness && harness.compiled.applied_layers.length > 0 && (
                  <span className="font-mono text-[10px] text-zinc-500">
                    layers: {harness.compiled.applied_layers.join(" → ")}
                  </span>
                )}
              </div>

              {!harness || harness.compiled.rules.length === 0 ? (
                <div className="rounded-lg border border-zinc-800/80 bg-zinc-900/20 px-4 py-4 text-xs text-zinc-500">
                  No active harness gates configured yet. Apply a preset above
                  or save custom YAML below.
                </div>
              ) : (
                <div className="divide-y divide-zinc-800/80 overflow-hidden rounded-lg border border-zinc-800/90 bg-zinc-900/25">
                  {harness.compiled.rules.map((rule) => (
                    <div
                      key={rule.id}
                      className="flex flex-wrap items-center justify-between gap-3 px-3.5 py-2.5"
                    >
                      <div className="min-w-0">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="font-mono text-[11px] text-indigo-300">
                            {rule.id}
                          </span>
                          <span className="text-xs font-medium text-zinc-100">
                            {rule.name}
                          </span>
                          {rule.locked && (
                            <span className="inline-flex items-center gap-0.5 rounded border border-amber-500/40 bg-amber-500/10 px-1.5 py-0.2 text-[10px] text-amber-300">
                              <Lock className="h-2.5 w-2.5" />
                              locked
                            </span>
                          )}
                        </div>
                        <div className="mt-0.5 text-[11px] text-zinc-400">
                          {summarizeGate(rule)}
                        </div>
                      </div>
                      <div className="flex items-center gap-1.5">
                        <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                          {rule.gate.kind}
                        </span>
                        {rule.scope.min_priority !== null && (
                          <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-amber-300">
                            ≤ P{rule.scope.min_priority}
                          </span>
                        )}
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </section>

            {/* Live YAML Editor */}
            <form onSubmit={handleSaveHarnessYaml} className="space-y-2">
              <div className="flex items-center justify-between">
                <label className="text-[11px] font-medium uppercase tracking-wider text-zinc-500">
                  Live Policy YAML (`project_db` layer)
                </label>
                <button
                  type="submit"
                  disabled={harnessBusy || !yamlDraft.trim()}
                  className="rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 transition hover:bg-white disabled:opacity-50"
                >
                  {harnessBusy ? "Saving..." : "Save Policy"}
                </button>
              </div>
              <textarea
                rows={14}
                value={yamlDraft}
                onChange={(e) => setYamlDraft(e.target.value)}
                spellCheck={false}
                placeholder="version: 1&#10;auto_complete_on_pass: true&#10;max_gate_retries: 3&#10;rules: []"
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 p-3 font-mono text-xs leading-relaxed text-zinc-200 focus:border-zinc-600 focus:outline-none"
              />
            </form>
          </div>
        )}

        {/* 2. MEMBERS & INVITES */}
        {section === "members" && (
          <div className="space-y-5">
            <div className="border-b border-zinc-800/80 pb-3">
              <h1 className="text-sm font-medium text-zinc-100">
                Members &amp; Invites
              </h1>
              <p className="mt-0.5 text-xs text-zinc-500">
                Manage RBAC project memberships and mint single-use invite links
                for teammates.
              </p>
            </div>

            {/* Project Members */}
            <section className="space-y-2.5">
              <div className="text-[11px] font-medium uppercase tracking-wider text-zinc-500">
                Project Members ({members.length})
              </div>
              {membersLoading ? (
                <div className="text-xs text-zinc-500">Loading members...</div>
              ) : members.length === 0 ? (
                <div className="rounded-lg border border-zinc-800/80 bg-zinc-900/20 px-4 py-4 text-xs text-zinc-500">
                  No project members listed.
                </div>
              ) : (
                <div className="divide-y divide-zinc-800/80 overflow-hidden rounded-lg border border-zinc-800/90 bg-zinc-900/25">
                  {members.map((m) => {
                    const isMe = m.principal_id === currentPrincipal.id;
                    const busy = memberBusyId === m.principal_id;
                    return (
                      <div
                        key={m.principal_id}
                        className="flex flex-wrap items-center justify-between gap-3 px-4 py-2.5"
                      >
                        <div className="min-w-0">
                          <div className="flex items-center gap-2">
                            <span className="font-mono text-xs text-zinc-100">
                              {isMe
                                ? `@${currentPrincipal.handle}`
                                : m.principal_id}
                            </span>
                            {isMe && (
                              <span className="rounded border border-emerald-500/30 bg-emerald-500/10 px-1.5 py-0.2 text-[10px] text-emerald-300">
                                you
                              </span>
                            )}
                          </div>
                          <div className="mt-0.5 font-mono text-[10px] text-zinc-500">
                            {m.principal_id} · added{" "}
                            {formatRelativeTime(m.created_at_ms)}
                          </div>
                        </div>
                        <div className="flex items-center gap-2">
                          <select
                            disabled={busy}
                            value={m.role}
                            onChange={(e) =>
                              void handleRoleChange(
                                m.principal_id,
                                e.target.value as ProjectRole,
                              )
                            }
                            className="rounded border border-zinc-800 bg-zinc-950 px-2 py-1 font-mono text-[11px] text-zinc-200 focus:border-zinc-600 focus:outline-none disabled:opacity-50"
                          >
                            <option value="project_admin">project_admin</option>
                            <option value="member">member</option>
                            <option value="viewer">viewer</option>
                          </select>
                          {!isMe && (
                            <button
                              type="button"
                              disabled={busy}
                              onClick={() =>
                                void handleRemoveMember(m.principal_id)
                              }
                              title="Remove member and close active SSE streams"
                              className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-400 hover:border-rose-500/40 hover:text-rose-300 disabled:opacity-50"
                            >
                              <Trash2 className="h-3 w-3" />
                              Remove
                            </button>
                          )}
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </section>

            {/* Create Invite Link */}
            <section className="rounded-lg border border-zinc-800/90 bg-zinc-900/30 p-4 space-y-3">
              <div className="flex items-center gap-2 text-xs font-medium text-zinc-100">
                <UserPlus className="h-3.5 w-3.5 text-emerald-400" />
                Create Invite Link
              </div>
              <form
                onSubmit={handleCreateInvite}
                className="grid gap-3 sm:grid-cols-4"
              >
                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">
                    Suggested Handle
                  </label>
                  <input
                    type="text"
                    value={inviteHandle}
                    onChange={(e) => setInviteHandle(e.target.value)}
                    placeholder="e.g. alex"
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                  />
                </div>
                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">
                    Project Role
                  </label>
                  <select
                    value={inviteProjectRole}
                    onChange={(e) =>
                      setInviteProjectRole(e.target.value as ProjectRole)
                    }
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value="project_admin">project_admin</option>
                    <option value="member">member</option>
                    <option value="viewer">viewer</option>
                  </select>
                </div>
                <div className="space-y-1">
                  <label className="text-[11px] text-zinc-400">
                    Server Role
                  </label>
                  <select
                    value={inviteServerRole}
                    onChange={(e) =>
                      setInviteServerRole(e.target.value as ServerRole)
                    }
                    className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value="user">user</option>
                    <option value="admin">admin</option>
                  </select>
                </div>
                <div className="flex items-end">
                  <button
                    type="submit"
                    disabled={inviteBusy}
                    className="inline-flex w-full items-center justify-center gap-1.5 rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 transition hover:bg-white disabled:opacity-50"
                  >
                    <Link2 className="h-3.5 w-3.5" />
                    {inviteBusy ? "Creating..." : "Create Invite"}
                  </button>
                </div>
              </form>

              {createdInvite && (
                <div className="rounded-md border border-emerald-500/35 bg-emerald-500/[0.06] p-3 space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-[11px] font-medium text-emerald-300">
                      One-time Invite URL ready
                    </span>
                    <button
                      type="button"
                      onClick={() =>
                        void copyText("invite_url", createdInvite.invite_url)
                      }
                      className="inline-flex items-center gap-1 rounded border border-emerald-500/40 bg-zinc-950 px-2 py-1 text-[11px] text-emerald-200 hover:bg-zinc-900"
                    >
                      {copiedKey === "invite_url" ? (
                        <>
                          <Check className="h-3 w-3 text-emerald-400" />
                          Copied URL
                        </>
                      ) : (
                        <>
                          <Copy className="h-3 w-3" />
                          Copy Invite URL
                        </>
                      )}
                    </button>
                  </div>
                  <div className="break-all rounded border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-[11px] text-zinc-200">
                    {createdInvite.invite_url}
                  </div>
                </div>
              )}
            </section>
          </div>
        )}

        {/* 3. CREDENTIALS & TOKENS */}
        {section === "credentials" && (
          <div className="space-y-5">
            <div className="border-b border-zinc-800/80 pb-3">
              <h1 className="text-sm font-medium text-zinc-100">
                Credentials &amp; Agent Tokens
              </h1>
              <p className="mt-0.5 text-xs text-zinc-500">
                Mint scoped `est_a_` tokens for BYOA agents or read-only
                subagents. Revoking a credential immediately tears down live SSE
                streams.
              </p>
            </div>

            {/* One-time minted token banner */}
            {mintedToken && (
              <div className="rounded-lg border border-emerald-500/40 bg-emerald-500/[0.07] p-3.5 space-y-2">
                <div className="flex items-center justify-between gap-2">
                  <div className="text-xs font-medium text-emerald-200">
                    Minted one-time token for{" "}
                    <span className="font-mono">{mintedToken.label}</span> (save
                    now — shown once)
                  </div>
                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() => void copyText("pat", mintedToken.token)}
                      className="inline-flex items-center gap-1 rounded border border-emerald-500/40 bg-zinc-950 px-2 py-1 text-[11px] text-emerald-200 hover:bg-zinc-900"
                    >
                      {copiedKey === "pat" ? (
                        <>
                          <Check className="h-3 w-3 text-emerald-400" />
                          Copied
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
                        void copyText(
                          "pat_export",
                          `export ESTADO_TOKEN=${mintedToken.token}`,
                        )
                      }
                      className="inline-flex items-center gap-1 rounded border border-zinc-700 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-200 hover:bg-zinc-900"
                    >
                      {copiedKey === "pat_export" ? "Copied export" : "Copy export"}
                    </button>
                  </div>
                </div>
                <div className="break-all rounded border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-[11px] text-emerald-300">
                  {mintedToken.token}
                </div>
              </div>
            )}

            {/* Mint Agent Token form */}
            <form
              onSubmit={handleMintPat}
              className="rounded-lg border border-zinc-800/90 bg-zinc-900/30 p-4 space-y-3"
            >
              <div className="flex items-center gap-2 text-xs font-medium text-zinc-100">
                <Plus className="h-3.5 w-3.5 text-emerald-400" />
                Mint Agent Token
              </div>
              <div className="flex flex-wrap items-center gap-3">
                <input
                  type="text"
                  required
                  value={patName}
                  onChange={(e) => setPatName(e.target.value)}
                  placeholder="Token name (e.g. macbook-runner, review-subagent)"
                  className="min-w-[220px] flex-1 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                />
                <label className="flex cursor-pointer items-center gap-1.5 text-xs text-zinc-300">
                  <input
                    type="checkbox"
                    checked={patBindProject}
                    onChange={(e) => setPatBindProject(e.target.checked)}
                  />
                  Bind to {project.slug}
                </label>
                <label className="flex cursor-pointer items-center gap-1.5 text-xs text-zinc-300">
                  <input
                    type="checkbox"
                    checked={patSubagentRo}
                    onChange={(e) => setPatSubagentRo(e.target.checked)}
                  />
                  Read-only (`subagent_ro`)
                </label>
                <button
                  type="submit"
                  disabled={mintBusy || !patName.trim()}
                  className="rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 transition hover:bg-white disabled:opacity-50"
                >
                  {mintBusy ? "Minting..." : "Mint Token"}
                </button>
              </div>
            </form>

            {/* Active Credentials List */}
            <section className="space-y-2.5">
              <div className="text-[11px] font-medium uppercase tracking-wider text-zinc-500">
                Active Credentials ({activeCredentials.length})
              </div>
              {credsLoading ? (
                <div className="text-xs text-zinc-500">
                  Loading credentials...
                </div>
              ) : activeCredentials.length === 0 ? (
                <div className="rounded-lg border border-zinc-800/80 bg-zinc-900/20 px-4 py-4 text-xs text-zinc-500">
                  No active credentials found.
                </div>
              ) : (
                <div className="divide-y divide-zinc-800/80 overflow-hidden rounded-lg border border-zinc-800/90 bg-zinc-900/25">
                  {activeCredentials.map((cred) => (
                    <div
                      key={cred.id}
                      className="flex flex-wrap items-center justify-between gap-3 px-4 py-2.5"
                    >
                      <div className="min-w-0 space-y-1">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="text-xs font-medium text-zinc-100">
                            {cred.name}
                          </span>
                          <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.2 font-mono text-[10px] text-zinc-300">
                            {cred.token_prefix}…
                          </span>
                          <span className="rounded border border-indigo-500/30 bg-indigo-500/10 px-1.5 py-0.2 font-mono text-[10px] text-indigo-300">
                            {cred.kind}
                          </span>
                        </div>
                        <div className="flex flex-wrap items-center gap-2 text-[10px] text-zinc-500">
                          <span className="font-mono">
                            scopes: {cred.scopes.join(", ") || "none"}
                          </span>
                          <span>
                            · last used:{" "}
                            {cred.last_used_at_ms
                              ? formatRelativeTime(cred.last_used_at_ms)
                              : "never"}
                          </span>
                        </div>
                      </div>
                      <button
                        type="button"
                        disabled={revokeBusyId === cred.id}
                        onClick={() => void handleRevokeCredential(cred)}
                        className="inline-flex items-center gap-1 rounded-md border border-rose-500/35 bg-rose-500/10 px-2.5 py-1 text-[11px] font-medium text-rose-200 transition hover:bg-rose-500/20 disabled:opacity-50"
                      >
                        <Trash2 className="h-3 w-3" />
                        {revokeBusyId === cred.id ? "Revoking..." : "Revoke"}
                      </button>
                    </div>
                  ))}
                </div>
              )}

              {revokedCredentials.length > 0 && (
                <div className="pt-2 text-[11px] text-zinc-500">
                  {revokedCredentials.length} revoked credential
                  {revokedCredentials.length === 1 ? "" : "s"} hidden from
                  active list.
                </div>
              )}
            </section>
          </div>
        )}

        {/* 4. ANALYST & INSIGHTS */}
        {section === "analyst" && (
          <div className="space-y-5">
            <div className="border-b border-zinc-800/80 pb-3">
              <h1 className="text-sm font-medium text-zinc-100">
                Optional Analyst &amp; Performance Insights
              </h1>
              <p className="mt-0.5 text-xs text-zinc-500">
                Attach a strictly read-only `analyst` agent and run deterministic
                7-suite performance reviews. The Insights tab stays hidden until
                at least one report exists.
              </p>
            </div>

            {analystToken && (
              <div className="rounded-lg border border-emerald-500/40 bg-emerald-500/[0.07] p-3.5 space-y-2">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs font-medium text-emerald-200">
                    One-time token for{" "}
                    <span className="font-mono">@{analystToken.handle}</span>
                  </span>
                  <div className="flex items-center gap-1.5">
                    <button
                      type="button"
                      onClick={() =>
                        void copyText("analyst_tok", analystToken.token)
                      }
                      className="inline-flex items-center gap-1 rounded border border-emerald-500/40 bg-zinc-950 px-2 py-1 text-[11px] text-emerald-200 hover:bg-zinc-900"
                    >
                      {copiedKey === "analyst_tok" ? (
                        <>
                          <Check className="h-3 w-3 text-emerald-400" />
                          Copied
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
                        void copyText(
                          "analyst_export",
                          `export ESTADO_TOKEN=${analystToken.token}`,
                        )
                      }
                      className="inline-flex items-center gap-1 rounded border border-zinc-700 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-200 hover:bg-zinc-900"
                    >
                      {copiedKey === "analyst_export"
                        ? "Copied export"
                        : "Copy export"}
                    </button>
                  </div>
                </div>
                <div className="break-all rounded border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-[11px] text-emerald-300">
                  {analystToken.token}
                </div>
              </div>
            )}

            <div className="grid gap-4 lg:grid-cols-2">
              {/* Attach Analyst Agent */}
              <form
                onSubmit={handleJoinAnalyst}
                className="flex flex-col justify-between gap-4 rounded-lg border border-zinc-800/90 bg-zinc-900/35 p-4"
              >
                <div className="space-y-3">
                  <div>
                    <div className="flex items-center justify-between gap-2">
                      <span className="text-xs font-semibold text-zinc-100">
                        Attach Optional `analyst` Agent
                      </span>
                      {activeAnalystAgents.length > 0 && (
                        <span className="rounded border border-emerald-500/30 bg-emerald-500/10 px-1.5 py-0.5 font-mono text-[10px] text-emerald-300">
                          {activeAnalystAgents.length} attached
                        </span>
                      )}
                    </div>
                    <p className="mt-1 text-[11px] text-zinc-400">
                      Scoped strictly to{" "}
                      <span className="font-mono text-zinc-300">
                        project:read, agent:observe, insight:write
                      </span>
                      . Mutually exclusive with the coordinator role.
                    </p>
                  </div>

                  {activeAnalystAgents.length > 0 && (
                    <div className="flex flex-wrap gap-1.5">
                      {activeAnalystAgents.map((a) => (
                        <span
                          key={a.principal_id}
                          className="rounded border border-zinc-800 bg-zinc-950 px-2 py-0.5 font-mono text-[11px] text-zinc-300"
                        >
                          @{a.handle}
                        </span>
                      ))}
                    </div>
                  )}

                  <div className="grid grid-cols-2 gap-2.5">
                    <div className="space-y-1">
                      <label className="text-[11px] text-zinc-400">
                        Agent Slug
                      </label>
                      <input
                        type="text"
                        required
                        value={analystSlug}
                        onChange={(e) => setAnalystSlug(e.target.value)}
                        placeholder="analyst"
                        className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                      />
                    </div>
                    <div className="space-y-1">
                      <label className="text-[11px] text-zinc-400">Tool</label>
                      <select
                        value={analystTool}
                        onChange={(e) => setAnalystTool(e.target.value)}
                        className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                      >
                        <option value="claude">claude</option>
                        <option value="agy">agy</option>
                        <option value="codex">codex</option>
                        <option value="custom">custom</option>
                      </select>
                    </div>
                  </div>
                </div>

                <button
                  type="submit"
                  disabled={analystBusy !== null}
                  className="inline-flex items-center justify-center gap-1.5 rounded-md border border-zinc-700 bg-zinc-900 px-3 py-2 text-xs font-medium text-zinc-100 transition hover:bg-zinc-800 disabled:opacity-50"
                >
                  <Sparkles className="h-3.5 w-3.5 text-indigo-400" />
                  {analystBusy === "join"
                    ? "Attaching..."
                    : "Attach Optional Analyst Agent"}
                </button>
              </form>

              {/* Run Performance Review Now */}
              <div className="flex flex-col justify-between gap-4 rounded-lg border border-zinc-800/90 bg-zinc-900/35 p-4">
                <div className="space-y-2">
                  <div className="flex items-center justify-between gap-2">
                    <span className="text-xs font-semibold text-zinc-100">
                      Run Performance Review Now
                    </span>
                    <span className="rounded border border-indigo-500/30 bg-indigo-500/10 px-1.5 py-0.5 font-mono text-[10px] text-indigo-300 tabular-nums">
                      {insightsCount} report{insightsCount === 1 ? "" : "s"}
                    </span>
                  </div>
                  <p className="text-[11px] leading-relaxed text-zinc-400">
                    Runs all 7 deterministic SQLite performance suites
                    immediately (`trigger: "manual"`) — measuring Q# latency,
                    blocked P0/P1 items, rework loops, harness rejections,
                    sizing calibration, scope creep, and agent effectiveness.
                  </p>
                  {analystRunResult && (
                    <div className="rounded-md border border-indigo-500/30 bg-indigo-500/10 px-3 py-2 text-[11px] text-indigo-200">
                      {analystRunResult}
                    </div>
                  )}
                </div>

                <div className="flex flex-wrap items-center gap-2">
                  <button
                    type="button"
                    disabled={analystBusy !== null}
                    onClick={() => void handleRunAnalyst()}
                    className="inline-flex flex-1 items-center justify-center gap-1.5 rounded-md bg-indigo-500 px-3 py-2 text-xs font-medium text-white transition hover:bg-indigo-400 disabled:opacity-50"
                  >
                    <Play className="h-3.5 w-3.5" />
                    {analystBusy === "run"
                      ? "Running Review..."
                      : "Run Performance Review Now"}
                  </button>
                  {insightsCount > 0 && (
                    <button
                      type="button"
                      onClick={onOpenInsights}
                      className="inline-flex items-center gap-1.5 rounded-md border border-zinc-700 bg-zinc-900 px-3 py-2 text-xs text-zinc-200 hover:bg-zinc-800"
                    >
                      <BarChart3 className="h-3.5 w-3.5 text-indigo-400" />
                      Open Insights
                    </button>
                  )}
                </div>
              </div>
            </div>
          </div>
        )}
      </div>
    </div>
  );
}
