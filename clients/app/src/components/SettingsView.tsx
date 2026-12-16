import { useCallback, useEffect, useState } from "react";
import {
  AlertTriangle,
  BarChart3,
  Bot,
  Check,
  CheckCircle2,
  ChevronDown,
  ChevronRight,
  Code2,
  Copy,
  Download,
  ExternalLink,
  FolderGit2,
  GitBranch,
  KeyRound,
  Laptop,
  Link2,
  Loader2,
  Lock,
  Play,
  Plus,
  RefreshCw,
  Save,
  ShieldAlert,
  ShieldCheck,
  SlidersHorizontal,
  Sparkles,
  Terminal,
  Trash2,
  Unlink,
  UserCheck,
  UserPlus,
  Users,
  X,
} from "lucide-react";
import {
  clonePolicySpec,
  getActiveSpecialists,
  getVerificationCommands,
  hasHighPriorityHumanApproval,
  hasSensitivePathHumanApproval,
  hasTestIntegrityGuard,
  isSpecAutonomous,
  parseCommandsInput,
  SENSITIVE_PATH_GLOBS,
  serializeHarnessYaml,
  setAutoCompleteOnPass,
  setMaxGateRetries,
  setVerificationCommands,
  SPECIALIST_OPTIONS,
  specFromCompiled,
  toggleHighPriorityHumanApproval,
  toggleSensitivePathHumanApproval,
  toggleSpecialist,
  toggleTestIntegrityGuard,
} from "../lib/harnessBuilder";
import { useBackHandler } from "../lib/backStack";
import { formatRelativeTime } from "../lib/workflow";
import type { EstadoTransport } from "../transport/types";
import type {
  AgentRosterEntry,
  CreateInviteResponse,
  CredentialRecord,
  ExternalIdentity,
  HarnessPolicySpec,
  HarnessPresetInfo,
  HarnessRule,
  InboundTrustPolicy,
  Principal,
  Project,
  ProjectConnector,
  ProjectHarnessResponse,
  ProjectMembership,
  ProjectRole,
  QuarantineItem,
  ServerRole,
  SyncProvider,
  V1ImportSummary,
} from "../types/estado";

type SettingsSection =
  | "harness"
  | "sync"
  | "members"
  | "credentials"
  | "analyst"
  | "danger";

interface SettingsViewProps {
  transport: EstadoTransport;
  project: Project;
  currentPrincipal: Principal;
  agents: AgentRosterEntry[];
  insightsCount: number;
  onRefresh: () => Promise<void>;
  onOpenInsights: () => void;
  onProjectDeleted?: (projectId: string) => Promise<void> | void;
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

function ToggleSwitch({
  checked,
  disabled,
  onChange,
  label,
}: {
  checked: boolean;
  disabled?: boolean;
  onChange: (next: boolean) => void;
  label: string;
}) {
  return (
    <button
      type="button"
      role="switch"
      aria-checked={checked}
      aria-label={label}
      disabled={disabled}
      onClick={() => onChange(!checked)}
      className={`relative inline-flex h-5 w-9 shrink-0 cursor-pointer items-center rounded-full border transition focus:outline-none disabled:cursor-not-allowed disabled:opacity-50 ${
        checked
          ? "border-emerald-500/60 bg-emerald-500/80"
          : "border-zinc-700 bg-zinc-800"
      }`}
    >
      <span
        className={`inline-block h-3.5 w-3.5 rounded-full bg-white shadow-xs transition-transform ${
          checked ? "translate-x-4" : "translate-x-0.5"
        }`}
      />
    </button>
  );
}

const EMPTY_POLICY_SPEC: HarnessPolicySpec = {
  version: 1,
  auto_complete_on_pass: true,
  max_gate_retries: 3,
  rules: [],
};

function providerDisplayName(provider: string): string {
  switch (provider.toLowerCase()) {
    case "github":
      return "GitHub";
    case "linear":
      return "Linear";
    case "google":
      return "Google";
    default:
      return provider;
  }
}

function isSafeHttpUrl(raw: string): boolean {
  return raw.startsWith("https://") || raw.startsWith("http://");
}

function connectorTargetLabel(conn: ProjectConnector): string | null {
  const repo = conn.config_json?.repo;
  if (typeof repo === "string" && repo.trim()) return repo.trim();
  const teamKey = conn.config_json?.team_key;
  if (typeof teamKey === "string" && teamKey.trim()) {
    return `team:${teamKey.trim()}`;
  }
  return null;
}

function quarantinePayloadPreview(item: QuarantineItem): string | null {
  const p = item.payload_json;
  if (!p || typeof p !== "object") return null;
  const candidate =
    (typeof p.body === "string" && p.body.trim()) ||
    (typeof p.title === "string" && p.title.trim()) ||
    (typeof p.summary === "string" && p.summary.trim()) ||
    null;
  if (!candidate) return null;
  return candidate.length > 200 ? `${candidate.slice(0, 197)}...` : candidate;
}

export function SettingsView({
  transport,
  project,
  currentPrincipal,
  agents,
  insightsCount,
  onRefresh,
  onOpenInsights,
  onProjectDeleted,
}: SettingsViewProps) {
  const [section, setSection] = useState<SettingsSection>("harness");
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  // Danger Zone: Delete Project state
  const [deleteDialogOpen, setDeleteDialogOpen] = useState(false);
  const [deleteConfirmSlug, setDeleteConfirmSlug] = useState("");
  const [deleteBusy, setDeleteBusy] = useState(false);

  useBackHandler(deleteDialogOpen, () => {
    if (!deleteBusy) setDeleteDialogOpen(false);
  });

  // Harness state
  const [presets, setPresets] = useState<HarnessPresetInfo[]>([]);
  const [harness, setHarness] = useState<ProjectHarnessResponse | null>(null);
  const [policyDraft, setPolicyDraft] =
    useState<HarnessPolicySpec>(EMPTY_POLICY_SPEC);
  const [selectedPresetId, setSelectedPresetId] = useState<string | null>(null);
  const [commandsInput, setCommandsInput] = useState("");
  const [yamlDraft, setYamlDraft] = useState("");
  const [yamlDirty, setYamlDirty] = useState(false);
  const [yamlManualEdit, setYamlManualEdit] = useState(false);
  const [advancedYamlOpen, setAdvancedYamlOpen] = useState(false);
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

  // v1 .estado/log import state
  const [importIncludeDone, setImportIncludeDone] = useState(true);
  const [importBusy, setImportBusy] = useState(false);
  const [importResult, setImportResult] = useState<V1ImportSummary | null>(null);
  const [importError, setImportError] = useState<string | null>(null);

  // Linked External Identities state (per logged-in human)
  const [identities, setIdentities] = useState<ExternalIdentity[]>([]);
  const [ghCliAvailable, setGhCliAvailable] = useState(false);
  const [identitiesLoading, setIdentitiesLoading] = useState(false);
  const [linkProvider, setLinkProvider] = useState<"github" | "linear">(
    "github",
  );
  const [linkMode, setLinkMode] = useState<"token" | "manual">("token");
  const [linkToken, setLinkToken] = useState("");
  const [linkUserId, setLinkUserId] = useState("");
  const [linkHandle, setLinkHandle] = useState("");
  const [linkBusy, setLinkBusy] = useState(false);
  const [ghCliBusy, setGhCliBusy] = useState(false);
  const [unlinkBusyId, setUnlinkBusyId] = useState<string | null>(null);

  // External Sync Connectors & Quarantine state (per project)
  const [connectors, setConnectors] = useState<ProjectConnector[]>([]);
  const [connectorsLoading, setConnectorsLoading] = useState(false);
  const [addConnectorOpen, setAddConnectorOpen] = useState(false);
  const [connProvider, setConnProvider] = useState<SyncProvider>("github");
  const [connName, setConnName] = useState("");
  const [connRepo, setConnRepo] = useState("");
  const [connTeamKey, setConnTeamKey] = useState("");
  const [connTrustPolicy, setConnTrustPolicy] =
    useState<InboundTrustPolicy>("project_members_only");
  const [connToken, setConnToken] = useState("");
  const [connAddBusy, setConnAddBusy] = useState(false);
  const [connBusyId, setConnBusyId] = useState<string | null>(null);

  const [quarantineItems, setQuarantineItems] = useState<QuarantineItem[]>([]);
  const [quarantineLoading, setQuarantineLoading] = useState(false);
  const [quarantineBusyId, setQuarantineBusyId] = useState<string | null>(null);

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
        transport.listHarnessPresets(project.id),
        transport.getProjectHarness(project.id),
      ]);
      setPresets(presetList);
      setHarness(projHarness);
      const dbLayer = projHarness.layers.find((l) => l.layer === "project_db");
      const fallbackLayer = projHarness.layers[projHarness.layers.length - 1];
      const compiledSpec =
        projHarness.compiled.rules.length > 0
          ? specFromCompiled(projHarness.compiled)
          : clonePolicySpec(
              presetList.find((p) => p.recommended)?.spec ??
                presetList[0]?.spec ??
                EMPTY_POLICY_SPEC,
            );

      setPolicyDraft(compiledSpec);
      const detectedCmds =
        getVerificationCommands(compiledSpec).length > 0
          ? getVerificationCommands(compiledSpec)
          : getVerificationCommands(presetList[0]?.spec ?? EMPTY_POLICY_SPEC);
      setCommandsInput(detectedCmds.join(", "));

      const initialYaml =
        dbLayer?.yaml_text ??
        fallbackLayer?.yaml_text ??
        serializeHarnessYaml(compiledSpec);
      setYamlDraft(initialYaml);
      setYamlDirty(false);
      setYamlManualEdit(false);

      const matched = presetList.find(
        (p) =>
          serializeHarnessYaml(p.spec).trim() ===
          serializeHarnessYaml(compiledSpec).trim(),
      );
      setSelectedPresetId(matched?.preset ?? null);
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

  const loadIdentities = useCallback(async () => {
    if (!transport.listMyIdentities) return;
    setIdentitiesLoading(true);
    try {
      const res = await transport.listMyIdentities();
      setIdentities(res.identities);
      setGhCliAvailable(Boolean(res.gh_cli_available));
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to load linked accounts",
      );
    } finally {
      setIdentitiesLoading(false);
    }
  }, [transport]);

  const loadSyncAndQuarantine = useCallback(async () => {
    if (transport.listSyncConnectors) setConnectorsLoading(true);
    if (transport.listSyncQuarantine) setQuarantineLoading(true);
    try {
      const [connList, quarList] = await Promise.all([
        transport.listSyncConnectors
          ? transport.listSyncConnectors(project.id)
          : Promise.resolve([] as ProjectConnector[]),
        transport.listSyncQuarantine
          ? transport.listSyncQuarantine(project.id, "pending")
          : Promise.resolve([] as QuarantineItem[]),
      ]);
      setConnectors(connList);
      setQuarantineItems(quarList);
    } catch (err) {
      setError(
        err instanceof Error
          ? err.message
          : "Failed to load external sync settings",
      );
    } finally {
      setConnectorsLoading(false);
      setQuarantineLoading(false);
    }
  }, [transport, project.id]);

  useEffect(() => {
    setImportResult(null);
    setImportError(null);
  }, [project.id]);

  useEffect(() => {
    setError(null);
    setNotice(null);
    if (section === "harness") void loadHarness();
    if (section === "sync") {
      void loadIdentities();
      void loadSyncAndQuarantine();
    }
    if (section === "members") void loadMembers();
    if (section === "credentials") void loadCredentials();
  }, [
    section,
    project.id,
    loadHarness,
    loadIdentities,
    loadSyncAndQuarantine,
    loadMembers,
    loadCredentials,
  ]);

  const updatePolicyDraft = (
    updater: (prev: HarnessPolicySpec) => HarnessPolicySpec,
    presetId: string | null = null,
  ) => {
    setPolicyDraft((prev) => {
      const next = updater(prev);
      setYamlDraft(serializeHarnessYaml(next));
      setYamlDirty(true);
      setYamlManualEdit(false);
      return next;
    });
    setSelectedPresetId(presetId);
    setNotice(null);
    setError(null);
  };

  const handleSelectPreset = (preset: HarnessPresetInfo) => {
    const nextSpec = clonePolicySpec(preset.spec);
    setPolicyDraft(nextSpec);
    setCommandsInput(getVerificationCommands(nextSpec).join(", "));
    setYamlDraft(preset.yaml.trim() ? preset.yaml : serializeHarnessYaml(nextSpec));
    setSelectedPresetId(preset.preset);
    setYamlDirty(true);
    setYamlManualEdit(false);
    setError(null);
    setNotice(
      `Loaded "${preset.label ?? preset.preset}" into the Visual Builder. Customize gates below or click Save Harness Policy.`,
    );
  };

  const handleCommandsChange = (raw: string) => {
    setCommandsInput(raw);
    const parsed = parseCommandsInput(raw);
    updatePolicyDraft((prev) => setVerificationCommands(prev, parsed), null);
  };

  const handleSaveHarnessPolicy = async (e?: React.FormEvent) => {
    e?.preventDefault();
    const yamlToSave = yamlManualEdit
      ? yamlDraft
      : serializeHarnessYaml(policyDraft);
    if (!yamlToSave.trim()) return;
    setHarnessBusy(true);
    setError(null);
    setNotice(null);
    try {
      const res = await transport.putProjectHarness(
        project.id,
        "project_db",
        yamlToSave,
      );
      setYamlDraft(res.layer.yaml_text);
      setHarness((prev) => ({
        layers: [
          ...(prev?.layers.filter((l) => l.layer !== "project_db") ?? []),
          res.layer,
        ],
        compiled: res.compiled,
      }));
      if (res.compiled.rules.length > 0 || !yamlManualEdit) {
        const refreshedSpec = specFromCompiled(res.compiled);
        setPolicyDraft(refreshedSpec);
        setCommandsInput(getVerificationCommands(refreshedSpec).join(", "));
      }
      setYamlDirty(false);
      setYamlManualEdit(false);
      setNotice(
        `Saved Harness Policy to project_db (${res.compiled.rules.length} active rule${res.compiled.rules.length === 1 ? "" : "s"}).`,
      );
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to save harness policy",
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
      const revokedChildren = res.revoked_children ?? 0;
      const cascadeNote =
        cred.kind === "agent_spawner" || revokedChildren > 0
          ? `, cascade-revoked ${revokedChildren} child agent session${revokedChildren === 1 ? "" : "s"}`
          : "";
      setNotice(
        `Revoked "${cred.name}" (${cred.token_prefix}…)${cascadeNote} — instant SSE teardown closed ${res.closed_streams} live stream${res.closed_streams === 1 ? "" : "s"}.`,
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

  const handleImportV1Log = async () => {
    if (!transport.importV1Log || !project.root_path) return;
    setImportBusy(true);
    setImportError(null);
    setImportResult(null);
    try {
      const summary = await transport.importV1Log(project.id, {
        include_done_tasks: importIncludeDone,
        include_resolved_questions: true,
        include_decisions: true,
      });
      setImportResult(summary);
      await onRefresh();
    } catch (err) {
      setImportError(
        err instanceof Error
          ? err.message
          : "Failed to import from v1 .estado/log",
      );
    } finally {
      setImportBusy(false);
    }
  };

  const handleLinkGithubViaCli = async () => {
    if (!transport.linkGithubViaCli) return;
    setGhCliBusy(true);
    setError(null);
    setNotice(null);
    try {
      const linked = await transport.linkGithubViaCli();
      await loadIdentities();
      setNotice(
        `Linked GitHub account ${linked.external_handle ? `@${linked.external_handle}` : linked.external_user_id} via gh CLI.`,
      );
    } catch (err) {
      setError(
        err instanceof Error
          ? err.message
          : "Failed to link GitHub account via gh CLI",
      );
    } finally {
      setGhCliBusy(false);
    }
  };

  const handleLinkIdentity = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!transport.linkExternalIdentity) return;
    if (linkMode === "token" && !linkToken.trim()) return;
    if (linkMode === "manual" && !linkUserId.trim()) return;
    setLinkBusy(true);
    setError(null);
    setNotice(null);
    try {
      const payload =
        linkMode === "token"
          ? { provider: linkProvider, token: linkToken.trim() }
          : {
              provider: linkProvider,
              external_user_id: linkUserId.trim(),
              external_handle: linkHandle.trim() || undefined,
            };
      const linked = await transport.linkExternalIdentity(payload);
      setLinkToken("");
      setLinkUserId("");
      setLinkHandle("");
      await loadIdentities();
      setNotice(
        `Linked ${providerDisplayName(linked.provider)} account (${linked.external_handle ? `@${linked.external_handle} · ` : ""}ID ${linked.external_user_id}).`,
      );
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to link external account",
      );
    } finally {
      setLinkBusy(false);
    }
  };

  const handleUnlinkIdentity = async (identity: ExternalIdentity) => {
    if (!transport.unlinkExternalIdentity) return;
    setUnlinkBusyId(identity.id);
    setError(null);
    setNotice(null);
    try {
      await transport.unlinkExternalIdentity(identity.id);
      await loadIdentities();
      setNotice(
        `Unlinked ${providerDisplayName(identity.provider)} account (${identity.external_handle ? `@${identity.external_handle}` : identity.external_user_id}).`,
      );
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to unlink external account",
      );
    } finally {
      setUnlinkBusyId(null);
    }
  };

  const handleCreateConnector = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!transport.createSyncConnector || !connName.trim()) return;
    setConnAddBusy(true);
    setError(null);
    setNotice(null);
    try {
      const created = await transport.createSyncConnector(project.id, {
        provider: connProvider,
        name: connName.trim(),
        repo:
          connProvider === "github" ? connRepo.trim() || undefined : undefined,
        team_key:
          connProvider === "linear"
            ? connTeamKey.trim() || undefined
            : undefined,
        inbound_trust_policy: connTrustPolicy,
        enabled: true,
        token: connToken.trim() || undefined,
      });
      setConnName("");
      setConnRepo("");
      setConnTeamKey("");
      setConnToken("");
      setConnTrustPolicy("project_members_only");
      setAddConnectorOpen(false);
      await loadSyncAndQuarantine();
      setNotice(
        `Added ${providerDisplayName(created.provider)} connector "${created.name}".`,
      );
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to create sync connector",
      );
    } finally {
      setConnAddBusy(false);
    }
  };

  const handleUpdateConnector = async (
    conn: ProjectConnector,
    nextPolicy: InboundTrustPolicy,
    nextEnabled: boolean,
  ) => {
    if (!transport.updateSyncConnectorPolicy) return;
    setConnBusyId(conn.id);
    setError(null);
    setNotice(null);
    try {
      const updated = await transport.updateSyncConnectorPolicy(
        project.id,
        conn.id,
        {
          inbound_trust_policy: nextPolicy,
          enabled: nextEnabled,
        },
      );
      setConnectors((prev) =>
        prev.map((c) => (c.id === updated.id ? updated : c)),
      );
      setNotice(
        `Updated "${updated.name}" (${updated.enabled ? "enabled" : "paused"}, policy: ${updated.inbound_trust_policy}).`,
      );
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to update connector policy",
      );
    } finally {
      setConnBusyId(null);
    }
  };

  const handleDeleteConnector = async (conn: ProjectConnector) => {
    if (!transport.deleteSyncConnector) return;
    setConnBusyId(conn.id);
    setError(null);
    setNotice(null);
    try {
      await transport.deleteSyncConnector(project.id, conn.id);
      await loadSyncAndQuarantine();
      setNotice(`Deleted sync connector "${conn.name}".`);
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to delete sync connector",
      );
    } finally {
      setConnBusyId(null);
    }
  };

  const handleDecideQuarantine = async (
    item: QuarantineItem,
    decision: "promoted" | "dismissed",
  ) => {
    if (!transport.decideSyncQuarantine) return;
    setQuarantineBusyId(item.id);
    setError(null);
    setNotice(null);
    try {
      await transport.decideSyncQuarantine(project.id, item.id, decision);
      await loadSyncAndQuarantine();
      setNotice(
        decision === "promoted"
          ? `Approved quarantined item from ${item.external_author_handle ? `@${item.external_author_handle}` : item.external_author_id}.`
          : `Dismissed quarantined item from ${item.external_author_handle ? `@${item.external_author_handle}` : item.external_author_id}.`,
      );
    } catch (err) {
      setError(
        err instanceof Error
          ? err.message
          : "Failed to decide quarantined item",
      );
    } finally {
      setQuarantineBusyId(null);
    }
  };

  const pendingQuarantineItems = quarantineItems.filter(
    (q) => q.status === "pending",
  );

  const activeAnalystAgents = agents.filter(
    (a) => a.role_profile === "analyst" && a.active,
  );
  const activeCredentials = credentials.filter((c) => !c.revoked_at_ms);
  const revokedCredentials = credentials.filter((c) => Boolean(c.revoked_at_ms));
  const activeChildCountByParent = activeCredentials.reduce((acc, cred) => {
    if (cred.kind === "agent_session" && cred.parent_credential_id) {
      acc.set(
        cred.parent_credential_id,
        (acc.get(cred.parent_credential_id) ?? 0) + 1,
      );
    }
    return acc;
  }, new Map<string, number>());
  const credentialNameById = new Map(credentials.map((c) => [c.id, c.name]));

  const subTabs: Array<{
    key: SettingsSection;
    label: string;
    icon: typeof ShieldCheck;
  }> = [
    { key: "harness", label: "Harness & Gates", icon: ShieldCheck },
    { key: "sync", label: "Linked Accounts & Sync", icon: Link2 },
    { key: "members", label: "Members & Invites", icon: Users },
    { key: "credentials", label: "Credentials & Tokens", icon: KeyRound },
    { key: "analyst", label: "Analyst & Insights", icon: BarChart3 },
    { key: "danger", label: "Danger Zone", icon: Trash2 },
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
          {project.root_path && (
            <div
              title={project.root_path}
              className="mt-1.5 inline-flex max-w-full items-center gap-1 rounded border border-zinc-800 bg-zinc-900/80 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400"
            >
              <FolderGit2 className="h-2.5 w-2.5 shrink-0 text-emerald-400" />
              <span className="truncate">{project.root_path}</span>
            </div>
          )}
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
                  t.key === "analyst" && active
                    ? "text-indigo-400"
                    : t.key === "danger"
                      ? "text-rose-400"
                      : ""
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

        {/* Import from v1 .estado/log card */}
        {project.root_path && transport.importV1Log && (
          <section className="rounded-lg border border-zinc-800/90 bg-zinc-900/35 px-4 py-3 space-y-2.5">
            <div className="flex flex-wrap items-center justify-between gap-3">
              <div className="min-w-0 space-y-1">
                <div className="flex flex-wrap items-center gap-2">
                  <Download className="h-3.5 w-3.5 shrink-0 text-sky-400" />
                  <span className="text-xs font-medium text-zinc-100">
                    Import from v1{" "}
                    <span className="font-mono text-sky-300">.estado/log</span>
                  </span>
                  <span
                    title={project.root_path}
                    className="inline-flex max-w-full items-center gap-1 rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400"
                  >
                    <FolderGit2 className="h-2.5 w-2.5 shrink-0 text-emerald-400" />
                    <span className="truncate">{project.root_path}</span>
                  </span>
                </div>
                <p className="text-[11px] text-zinc-500">
                  Pull tasks, subtasks, questions &amp; decisions into v2.
                  Read-only &amp; idempotent — your v1 log stays untouched.
                </p>
              </div>
              <div className="flex flex-wrap items-center gap-3">
                <label className="flex cursor-pointer items-center gap-1.5 text-xs text-zinc-300">
                  <input
                    type="checkbox"
                    checked={importIncludeDone}
                    disabled={importBusy}
                    onChange={(e) => setImportIncludeDone(e.target.checked)}
                    className="h-3.5 w-3.5 rounded border-zinc-700 bg-zinc-950 accent-sky-400"
                  />
                  Include done tasks
                </label>
                <button
                  type="button"
                  disabled={importBusy}
                  onClick={() => void handleImportV1Log()}
                  className="inline-flex items-center gap-1.5 rounded-md border border-sky-500/40 bg-sky-500/15 px-3 py-1.5 text-xs font-medium text-sky-200 transition hover:bg-sky-500/25 disabled:opacity-50"
                >
                  {importBusy ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  ) : (
                    <Download className="h-3.5 w-3.5" />
                  )}
                  {importBusy ? "Importing..." : "Import v1 log"}
                </button>
              </div>
            </div>

            {importResult && (
              <div className="flex items-center gap-2 rounded-md border border-emerald-500/30 bg-emerald-500/10 px-3 py-2 text-xs text-emerald-200">
                <CheckCircle2 className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
                <span>
                  Imported {importResult.tasks_imported}{" "}
                  {importResult.tasks_imported === 1 ? "task" : "tasks"},{" "}
                  {importResult.subtasks_imported}{" "}
                  {importResult.subtasks_imported === 1
                    ? "subtask"
                    : "subtasks"}
                  , {importResult.questions_imported}{" "}
                  {importResult.questions_imported === 1
                    ? "question"
                    : "questions"}
                  , {importResult.decisions_imported}{" "}
                  {importResult.decisions_imported === 1
                    ? "decision"
                    : "decisions"}{" "}
                  ({importResult.skipped_existing} already imported).
                </span>
              </div>
            )}

            {importError && (
              <div className="flex items-center gap-2 rounded-md border border-rose-500/30 bg-rose-500/10 px-3 py-2 text-xs text-rose-200">
                <AlertTriangle className="h-3.5 w-3.5 shrink-0 text-rose-400" />
                <span>{importError}</span>
              </div>
            )}
          </section>
        )}

        {/* 1. HARNESS & GATES */}
        {section === "harness" && (
          <div className="space-y-6">
            <div className="flex flex-wrap items-start justify-between gap-3 border-b border-zinc-800/80 pb-3">
              <div className="min-w-0">
                <div className="flex flex-wrap items-center gap-2">
                  <h1 className="text-sm font-medium text-zinc-100">
                    Harness &amp; Quality Gates
                  </h1>
                  {project.root_path && (
                    <span
                      title={`Attached local folder: ${project.root_path}`}
                      className="inline-flex max-w-full items-center gap-1 rounded border border-zinc-800 bg-zinc-900/80 px-2 py-0.5 font-mono text-[10px] text-zinc-300"
                    >
                      <FolderGit2 className="h-3 w-3 shrink-0 text-emerald-400" />
                      <span className="truncate">{project.root_path}</span>
                    </span>
                  )}
                </div>
                <p className="mt-0.5 text-xs text-zinc-500">
                  Pick a preset starting point and compose deterministic checks,
                  specialist reviewers, and human sign-off rules visually for{" "}
                  <span className="font-mono text-zinc-300">{project.slug}</span>.
                </p>
              </div>
              <div className="flex flex-wrap items-center gap-2">
                {yamlDirty && (
                  <span className="rounded-full border border-amber-500/40 bg-amber-500/10 px-2 py-0.5 text-[10px] font-medium text-amber-200">
                    Unsaved changes
                  </span>
                )}
                <button
                  type="button"
                  disabled={harnessBusy || !yamlDraft.trim()}
                  onClick={() => void handleSaveHarnessPolicy()}
                  className="inline-flex items-center gap-1.5 rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 transition hover:bg-white disabled:opacity-50"
                >
                  <Save className="h-3.5 w-3.5" />
                  {harnessBusy ? "Saving..." : "Save Harness Policy"}
                </button>
              </div>
            </div>

            {/* 6-Preset Lineup Cards */}
            <section className="space-y-2.5">
              <div className="flex items-center justify-between gap-2">
                <span className="text-[11px] font-medium uppercase tracking-wider text-zinc-500">
                  Harness Presets ({presets.length})
                </span>
                <span className="text-[11px] text-zinc-500">
                  Select a preset to populate the Visual Builder below
                </span>
              </div>
              {harnessLoading && presets.length === 0 ? (
                <div className="text-xs text-zinc-500">Loading presets...</div>
              ) : (
                <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
                  {presets.map((preset) => {
                    const isSelected = selectedPresetId === preset.preset;
                    const ruleCount = preset.spec.rules.length;
                    const isAutonomous =
                      preset.autonomous ?? isSpecAutonomous(preset.spec);
                    return (
                      <div
                        key={preset.preset}
                        className={`flex flex-col justify-between gap-3 rounded-lg border p-3.5 transition ${
                          isSelected
                            ? "border-indigo-500/70 bg-indigo-500/[0.07] ring-1 ring-inset ring-indigo-500/30"
                            : "border-zinc-800/90 bg-zinc-900/35 hover:border-zinc-700"
                        }`}
                      >
                        <div className="space-y-2">
                          <div className="flex flex-wrap items-start justify-between gap-1.5">
                            <div className="min-w-0">
                              <div className="flex flex-wrap items-center gap-1.5">
                                <span className="text-xs font-semibold text-zinc-100">
                                  {preset.label ?? preset.preset}
                                </span>
                                {preset.recommended && (
                                  <span className="inline-flex items-center gap-0.5 rounded-full border border-indigo-400/40 bg-indigo-500/20 px-1.5 py-0.2 text-[9px] font-semibold uppercase tracking-wide text-indigo-200">
                                    <Sparkles className="h-2.5 w-2.5" />
                                    Recommended
                                  </span>
                                )}
                              </div>
                              <div className="mt-0.5 font-mono text-[10px] text-zinc-500">
                                {preset.preset}
                              </div>
                            </div>
                            <span className="shrink-0 rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                              {ruleCount} gate{ruleCount === 1 ? "" : "s"}
                            </span>
                          </div>

                          <div className="flex flex-wrap items-center gap-1.5">
                            {isAutonomous ? (
                              <span className="inline-flex items-center gap-1 rounded border border-emerald-500/35 bg-emerald-500/10 px-1.5 py-0.5 text-[10px] font-medium text-emerald-300">
                                <Bot className="h-2.5 w-2.5" />
                                Autonomous
                              </span>
                            ) : (
                              <span className="inline-flex items-center gap-1 rounded border border-amber-500/35 bg-amber-500/10 px-1.5 py-0.5 text-[10px] font-medium text-amber-200">
                                <UserCheck className="h-2.5 w-2.5" />
                                Human-Gated
                              </span>
                            )}
                          </div>

                          <p className="text-[11px] leading-relaxed text-zinc-400">
                            {preset.description}
                          </p>
                        </div>

                        <div className="flex items-center justify-end pt-1">
                          <button
                            type="button"
                            disabled={harnessBusy}
                            onClick={() => handleSelectPreset(preset)}
                            className={`inline-flex items-center gap-1 rounded-md border px-2.5 py-1 text-[11px] font-medium transition disabled:opacity-50 ${
                              isSelected
                                ? "border-indigo-400/60 bg-indigo-500/25 text-indigo-100"
                                : "border-zinc-700 bg-zinc-950 text-zinc-200 hover:border-indigo-500/50 hover:bg-indigo-500/15 hover:text-indigo-200"
                            }`}
                          >
                            {isSelected ? (
                              <>
                                <Check className="h-3 w-3" />
                                Selected
                              </>
                            ) : (
                              "Select"
                            )}
                          </button>
                        </div>
                      </div>
                    );
                  })}
                </div>
              )}
            </section>

            {/* Composable Visual Harness Builder */}
            <section className="rounded-xl border border-zinc-800/90 bg-zinc-900/30 p-4 space-y-4">
              <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-800/70 pb-3">
                <div className="flex items-center gap-2">
                  <SlidersHorizontal className="h-4 w-4 text-indigo-400" />
                  <div>
                    <div className="text-xs font-semibold text-zinc-100">
                      Visual Gate Modifiers
                    </div>
                    <div className="text-[11px] text-zinc-500">
                      Toggle quality &amp; safety gates directly — YAML updates
                      live with zero hand-editing.
                    </div>
                  </div>
                </div>
                <div className="flex flex-wrap items-center gap-1.5 font-mono text-[10px]">
                  {isSpecAutonomous(policyDraft) ? (
                    <span className="inline-flex items-center gap-1 rounded border border-emerald-500/35 bg-emerald-500/10 px-2 py-0.5 text-emerald-300">
                      <Bot className="h-3 w-3" />
                      Autonomous Draft
                    </span>
                  ) : (
                    <span className="inline-flex items-center gap-1 rounded border border-amber-500/35 bg-amber-500/10 px-2 py-0.5 text-amber-200">
                      <UserCheck className="h-3 w-3" />
                      Human-Gated Draft
                    </span>
                  )}
                  <span className="rounded border border-zinc-800 bg-zinc-950 px-2 py-0.5 text-zinc-400">
                    {policyDraft.rules.length} rule
                    {policyDraft.rules.length === 1 ? "" : "s"}
                  </span>
                </div>
              </div>

              {/* Core Gate Toggles Grid */}
              <div className="grid gap-3 md:grid-cols-2">
                {/* 1. Sensitive Path Human Approval */}
                <div className="flex items-start justify-between gap-3 rounded-lg border border-zinc-800/80 bg-zinc-950/60 p-3">
                  <div className="min-w-0 space-y-1">
                    <div className="flex items-center gap-1.5 text-xs font-medium text-zinc-100">
                      <ShieldAlert className="h-3.5 w-3.5 shrink-0 text-amber-400" />
                      Human Approval on Sensitive Paths
                    </div>
                    <p className="text-[11px] text-zinc-400">
                      Require explicit human sign-off when touched files match
                      auth, migrations, security, or RBAC globs.
                    </p>
                    <div className="flex flex-wrap gap-1 pt-0.5">
                      {SENSITIVE_PATH_GLOBS.map((g) => (
                        <span
                          key={g}
                          className="rounded border border-zinc-800 bg-zinc-900 px-1.5 py-0.2 font-mono text-[9px] text-zinc-400"
                        >
                          {g}
                        </span>
                      ))}
                    </div>
                  </div>
                  <ToggleSwitch
                    checked={hasSensitivePathHumanApproval(policyDraft)}
                    disabled={harnessBusy}
                    label="Human Approval on Sensitive Paths"
                    onChange={(enabled) =>
                      updatePolicyDraft((prev) =>
                        toggleSensitivePathHumanApproval(prev, enabled),
                      )
                    }
                  />
                </div>

                {/* 2. P0/P1 Priority Human Approval */}
                <div className="flex items-start justify-between gap-3 rounded-lg border border-zinc-800/80 bg-zinc-950/60 p-3">
                  <div className="min-w-0 space-y-1">
                    <div className="flex items-center gap-1.5 text-xs font-medium text-zinc-100">
                      <UserCheck className="h-3.5 w-3.5 shrink-0 text-amber-400" />
                      Human Approval on P0/P1 Priority Tasks
                    </div>
                    <p className="text-[11px] text-zinc-400">
                      Escalate critical and high-priority tasks (
                      <span className="font-mono text-zinc-300">
                        min_priority: 1
                      </span>
                      ) for human review before completion.
                    </p>
                  </div>
                  <ToggleSwitch
                    checked={hasHighPriorityHumanApproval(policyDraft)}
                    disabled={harnessBusy}
                    label="Human Approval on P0/P1 Priority Tasks"
                    onChange={(enabled) =>
                      updatePolicyDraft((prev) =>
                        toggleHighPriorityHumanApproval(prev, enabled),
                      )
                    }
                  />
                </div>

                {/* 3. Test-Integrity Guard */}
                <div className="flex items-start justify-between gap-3 rounded-lg border border-zinc-800/80 bg-zinc-950/60 p-3">
                  <div className="min-w-0 space-y-1">
                    <div className="flex items-center gap-1.5 text-xs font-medium text-zinc-100">
                      <ShieldCheck className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
                      Guard Against Deleted / Skipped Tests
                    </div>
                    <p className="text-[11px] text-zinc-400">
                      Adds a deterministic{" "}
                      <span className="font-mono text-zinc-300">
                        test-integrity-guard
                      </span>{" "}
                      check blocking newly added{" "}
                      <span className="font-mono text-zinc-300">#[ignore]</span>,{" "}
                      <span className="font-mono text-zinc-300">.skip()</span>,
                      or skipped test markers.
                    </p>
                  </div>
                  <ToggleSwitch
                    checked={hasTestIntegrityGuard(policyDraft)}
                    disabled={harnessBusy}
                    label="Guard Against Deleted or Skipped Tests"
                    onChange={(enabled) =>
                      updatePolicyDraft((prev) =>
                        toggleTestIntegrityGuard(prev, enabled),
                      )
                    }
                  />
                </div>

                {/* 4. Auto-Complete & Max Retry Cap */}
                <div className="flex flex-col justify-between gap-2.5 rounded-lg border border-zinc-800/80 bg-zinc-950/60 p-3">
                  <div className="flex items-start justify-between gap-3">
                    <div className="min-w-0 space-y-0.5">
                      <div className="text-xs font-medium text-zinc-100">
                        Auto-Complete When All Gates Pass
                      </div>
                      <p className="text-[11px] text-zinc-400">
                        Automatically transition tasks to{" "}
                        <span className="font-mono text-zinc-300">done</span>{" "}
                        once every required gate succeeds.
                      </p>
                    </div>
                    <ToggleSwitch
                      checked={policyDraft.auto_complete_on_pass}
                      disabled={harnessBusy}
                      label="Auto-Complete When All Gates Pass"
                      onChange={(enabled) =>
                        updatePolicyDraft((prev) =>
                          setAutoCompleteOnPass(prev, enabled),
                        )
                      }
                    />
                  </div>
                  <div className="flex items-center justify-between gap-2 border-t border-zinc-800/70 pt-2">
                    <label
                      htmlFor="harness-max-retries"
                      className="text-[11px] text-zinc-400"
                    >
                      Max Retry Loop Cap
                    </label>
                    <select
                      id="harness-max-retries"
                      disabled={harnessBusy}
                      value={policyDraft.max_gate_retries}
                      onChange={(e) =>
                        updatePolicyDraft((prev) =>
                          setMaxGateRetries(prev, Number(e.target.value)),
                        )
                      }
                      className="rounded border border-zinc-700 bg-zinc-900 px-2 py-1 font-mono text-[11px] text-zinc-100 focus:border-zinc-500 focus:outline-none disabled:opacity-50"
                    >
                      {[1, 2, 3, 4, 5].map((n) => (
                        <option key={n} value={n}>
                          {n} {n === 1 ? "retry" : "retries"}
                          {n === 3 ? " (default)" : ""}
                        </option>
                      ))}
                    </select>
                  </div>
                </div>
              </div>

              {/* 5. Verification Commands */}
              <div className="space-y-1.5 rounded-lg border border-zinc-800/80 bg-zinc-950/60 p-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <label
                    htmlFor="harness-verify-commands"
                    className="flex items-center gap-1.5 text-xs font-medium text-zinc-100"
                  >
                    <Terminal className="h-3.5 w-3.5 text-emerald-400" />
                    Verification Commands
                  </label>
                  <span className="text-[10px] text-zinc-500">
                    Comma or newline separated · updates deterministic_check rules
                  </span>
                </div>
                <textarea
                  id="harness-verify-commands"
                  rows={2}
                  disabled={harnessBusy}
                  value={commandsInput}
                  onChange={(e) => handleCommandsChange(e.target.value)}
                  spellCheck={false}
                  placeholder="cargo test, npm test"
                  className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none disabled:opacity-50"
                />
              </div>

              {/* 6. Specialist Reviewers Chips */}
              <div className="space-y-2 rounded-lg border border-zinc-800/80 bg-zinc-950/60 p-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div>
                    <div className="text-xs font-medium text-zinc-100">
                      Specialist Reviewers
                    </div>
                    <p className="text-[11px] text-zinc-400">
                      Click lenses to add or remove parallel{" "}
                      <span className="font-mono text-zinc-300">
                        specialist_pipeline
                      </span>{" "}
                      reviewers (auto-spawns fix subtasks on findings).
                    </p>
                  </div>
                  <span className="font-mono text-[10px] text-zinc-500">
                    {getActiveSpecialists(policyDraft).length} active
                  </span>
                </div>
                <div className="flex flex-wrap gap-2">
                  {SPECIALIST_OPTIONS.map((specName) => {
                    const active =
                      getActiveSpecialists(policyDraft).includes(specName);
                    return (
                      <button
                        key={specName}
                        type="button"
                        disabled={harnessBusy}
                        onClick={() =>
                          updatePolicyDraft((prev) =>
                            toggleSpecialist(prev, specName),
                          )
                        }
                        className={`inline-flex items-center gap-1.5 rounded-full border px-2.5 py-1 font-mono text-[11px] transition disabled:opacity-50 ${
                          active
                            ? "border-indigo-500/60 bg-indigo-500/20 text-indigo-200"
                            : "border-zinc-800 bg-zinc-900 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
                        }`}
                      >
                        {active ? (
                          <Check className="h-3 w-3 text-indigo-300" />
                        ) : (
                          <Plus className="h-3 w-3 text-zinc-500" />
                        )}
                        {specName}
                      </button>
                    );
                  })}
                </div>
              </div>

              {/* Save Footer */}
              <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
                <span className="text-[11px] text-zinc-500">
                  Saves to{" "}
                  <span className="font-mono text-zinc-400">project_db</span>{" "}
                  layer and recompiles effective rules immediately.
                </span>
                <button
                  type="button"
                  disabled={harnessBusy || !yamlDraft.trim()}
                  onClick={() => void handleSaveHarnessPolicy()}
                  className="inline-flex items-center gap-1.5 rounded-md bg-zinc-100 px-3.5 py-1.5 text-xs font-medium text-zinc-950 transition hover:bg-white disabled:opacity-50"
                >
                  <Save className="h-3.5 w-3.5" />
                  {harnessBusy ? "Saving..." : "Save Harness Policy"}
                </button>
              </div>
            </section>

            {/* Active Compiled Rules */}
            <section className="space-y-2.5">
              <div className="flex flex-wrap items-center justify-between gap-2">
                <span className="text-[11px] font-medium uppercase tracking-wider text-zinc-500">
                  Active Compiled Rules ({harness?.compiled.rules.length ?? 0})
                </span>
                {harness && (
                  <div className="flex flex-wrap items-center gap-2 font-mono text-[10px] text-zinc-500">
                    <span className="rounded border border-zinc-800 bg-zinc-900 px-1.5 py-0.5 text-zinc-400">
                      max_retries={harness.compiled.max_gate_retries}
                    </span>
                    <span className="rounded border border-zinc-800 bg-zinc-900 px-1.5 py-0.5 text-zinc-400">
                      auto_complete={String(harness.compiled.auto_complete_on_pass)}
                    </span>
                    {harness.compiled.applied_layers.length > 0 && (
                      <span>
                        layers: {harness.compiled.applied_layers.join(" → ")}
                      </span>
                    )}
                  </div>
                )}
              </div>

              {!harness || harness.compiled.rules.length === 0 ? (
                <div className="rounded-lg border border-zinc-800/80 bg-zinc-900/20 px-4 py-4 text-xs text-zinc-500">
                  No active harness gates saved yet. Select a preset above,
                  customize toggles, and click Save Harness Policy.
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
                      <div className="flex flex-wrap items-center gap-1.5">
                        <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-zinc-400">
                          {rule.gate.kind}
                        </span>
                        {rule.scope.path_globs.length > 0 && (
                          <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.5 font-mono text-[10px] text-sky-300">
                            {rule.scope.path_globs.length} glob
                            {rule.scope.path_globs.length === 1 ? "" : "s"}
                          </span>
                        )}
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

            {/* Collapsible Advanced YAML Editor */}
            <section className="overflow-hidden rounded-lg border border-zinc-800/90 bg-zinc-900/20">
              <button
                type="button"
                onClick={() => setAdvancedYamlOpen((open) => !open)}
                className="flex w-full items-center justify-between gap-2 px-3.5 py-2.5 text-left transition hover:bg-zinc-900/60"
              >
                <span className="inline-flex items-center gap-2 text-xs font-medium text-zinc-300">
                  {advancedYamlOpen ? (
                    <ChevronDown className="h-3.5 w-3.5 text-zinc-500" />
                  ) : (
                    <ChevronRight className="h-3.5 w-3.5 text-zinc-500" />
                  )}
                  <Code2 className="h-3.5 w-3.5 text-zinc-400" />
                  Advanced YAML Editor (`project_db` layer)
                </span>
                <span className="font-mono text-[10px] text-zinc-500">
                  {yamlManualEdit
                    ? "custom raw YAML"
                    : advancedYamlOpen
                      ? "hide"
                      : "inspect or edit raw YAML"}
                </span>
              </button>

              {advancedYamlOpen && (
                <form
                  onSubmit={handleSaveHarnessPolicy}
                  className="space-y-2.5 border-t border-zinc-800/80 p-3.5"
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <span className="text-[11px] text-zinc-500">
                      Auto-synced from Visual Builder above. Editing raw YAML
                      directly overrides the visual draft on save.
                    </span>
                    <button
                      type="submit"
                      disabled={harnessBusy || !yamlDraft.trim()}
                      className="inline-flex items-center gap-1.5 rounded-md border border-zinc-700 bg-zinc-900 px-3 py-1 text-xs font-medium text-zinc-100 transition hover:bg-zinc-800 disabled:opacity-50"
                    >
                      <Save className="h-3 w-3" />
                      {harnessBusy ? "Saving..." : "Save Raw YAML"}
                    </button>
                  </div>
                  <textarea
                    rows={14}
                    value={yamlDraft}
                    onChange={(e) => {
                      setYamlDraft(e.target.value);
                      setYamlDirty(true);
                      setYamlManualEdit(true);
                    }}
                    spellCheck={false}
                    placeholder="version: 1&#10;auto_complete_on_pass: true&#10;max_gate_retries: 3&#10;rules: []"
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 p-3 font-mono text-xs leading-relaxed text-zinc-200 focus:border-zinc-600 focus:outline-none"
                  />
                </form>
              )}
            </section>
          </div>
        )}

        {/* 2. LINKED ACCOUNTS & EXTERNAL SYNC */}
        {section === "sync" && (
          <div className="space-y-6">
            <div className="flex flex-wrap items-start justify-between gap-3 border-b border-zinc-800/80 pb-3">
              <div className="min-w-0">
                <h1 className="text-sm font-medium text-zinc-100">
                  Linked Accounts &amp; External Sync
                </h1>
                <p className="mt-0.5 text-xs text-zinc-500">
                  Map your external GitHub/Linear accounts independently of how
                  you sign in, and configure project sync connectors &amp;
                  inbound quarantine rules.
                </p>
              </div>
              <button
                type="button"
                onClick={() => {
                  void loadIdentities();
                  void loadSyncAndQuarantine();
                }}
                className="inline-flex items-center gap-1.5 rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-300 transition hover:border-zinc-700 hover:text-zinc-100"
              >
                <RefreshCw className="h-3 w-3" />
                Refresh
              </button>
            </div>

            {/* Card 1: Linked Accounts (GitHub / Linear) */}
            <section className="rounded-lg border border-zinc-800/90 bg-zinc-900/30 p-4 space-y-4">
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div className="min-w-0 space-y-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <Link2 className="h-4 w-4 shrink-0 text-emerald-400" />
                    <h2 className="text-xs font-semibold text-zinc-100">
                      Linked Accounts (GitHub / Linear)
                    </h2>
                    <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.2 font-mono text-[10px] text-zinc-400">
                      @{currentPrincipal.handle}
                    </span>
                  </div>
                  <p className="text-[11px] leading-relaxed text-zinc-400">
                    Independent of how you sign in (Local, Google, Passkey).
                    Linking your immutable GitHub or Linear user ID lets{" "}
                    <span className="font-mono text-zinc-200">
                      Project members only
                    </span>{" "}
                    trust your external comments &amp; edits.
                  </p>
                </div>

                {ghCliAvailable && transport.linkGithubViaCli && (
                  <button
                    type="button"
                    disabled={ghCliBusy}
                    onClick={() => void handleLinkGithubViaCli()}
                    className="inline-flex shrink-0 items-center gap-1.5 rounded-md border border-emerald-500/40 bg-emerald-500/15 px-3 py-1.5 text-xs font-medium text-emerald-200 transition hover:bg-emerald-500/25 disabled:opacity-50"
                  >
                    {ghCliBusy ? (
                      <Loader2 className="h-3.5 w-3.5 animate-spin" />
                    ) : (
                      <Terminal className="h-3.5 w-3.5 text-emerald-400" />
                    )}
                    {ghCliBusy ? "Linking..." : "Link GitHub via gh CLI"}
                  </button>
                )}
              </div>

              {/* Existing linked accounts */}
              {identitiesLoading && identities.length === 0 ? (
                <div className="text-xs text-zinc-500">
                  Loading linked accounts...
                </div>
              ) : identities.length === 0 ? (
                <div className="rounded-md border border-dashed border-zinc-800 bg-zinc-950/50 px-3.5 py-3 text-xs text-zinc-500">
                  No external accounts linked yet. Link your GitHub or Linear
                  account below so inbound sync recognizes your edits.
                </div>
              ) : (
                <div className="divide-y divide-zinc-800/80 overflow-hidden rounded-lg border border-zinc-800/90 bg-zinc-950/60">
                  {identities.map((ident) => (
                    <div
                      key={ident.id}
                      className="flex flex-wrap items-center justify-between gap-3 px-3.5 py-2.5"
                    >
                      <div className="min-w-0 space-y-0.5">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="rounded border border-zinc-700/80 bg-zinc-900 px-1.5 py-0.2 font-mono text-[10px] font-medium text-zinc-200">
                            {providerDisplayName(ident.provider)}
                          </span>
                          {ident.external_handle && (
                            <span className="font-mono text-xs font-medium text-zinc-100">
                              @{ident.external_handle}
                            </span>
                          )}
                          <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.2 font-mono text-[10px] text-zinc-400">
                            ID: {ident.external_user_id}
                          </span>
                          {ident.verified && (
                            <span className="inline-flex items-center gap-1 rounded border border-emerald-500/35 bg-emerald-500/10 px-1.5 py-0.2 text-[10px] font-medium text-emerald-300">
                              <CheckCircle2 className="h-2.5 w-2.5" />
                              Verified
                            </span>
                          )}
                        </div>
                        <div className="flex flex-wrap items-center gap-2 text-[10px] text-zinc-500">
                          {ident.email && <span>{ident.email}</span>}
                          <span>
                            {ident.email ? "· " : ""}linked{" "}
                            {formatRelativeTime(ident.linked_at_ms)}
                          </span>
                        </div>
                      </div>
                      {transport.unlinkExternalIdentity && (
                        <button
                          type="button"
                          disabled={unlinkBusyId === ident.id}
                          onClick={() => void handleUnlinkIdentity(ident)}
                          className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1 text-[11px] text-zinc-400 transition hover:border-rose-500/40 hover:text-rose-300 disabled:opacity-50"
                        >
                          <Unlink className="h-3 w-3" />
                          {unlinkBusyId === ident.id
                            ? "Unlinking..."
                            : "Unlink"}
                        </button>
                      )}
                    </div>
                  ))}
                </div>
              )}

              {/* Compact inline link form */}
              {transport.linkExternalIdentity && (
                <form
                  onSubmit={handleLinkIdentity}
                  className="rounded-lg border border-zinc-800/80 bg-zinc-950/50 p-3 space-y-2.5"
                >
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="flex flex-wrap items-center gap-2">
                      <select
                        aria-label="External provider"
                        value={linkProvider}
                        onChange={(e) =>
                          setLinkProvider(
                            e.target.value as "github" | "linear",
                          )
                        }
                        className="rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                      >
                        <option value="github">GitHub</option>
                        <option value="linear">Linear</option>
                      </select>

                      <div className="inline-flex rounded-md border border-zinc-800 bg-zinc-900 p-0.5 text-[11px]">
                        <button
                          type="button"
                          onClick={() => setLinkMode("token")}
                          className={`rounded px-2.5 py-1 font-medium transition ${
                            linkMode === "token"
                              ? "bg-zinc-800 text-zinc-100"
                              : "text-zinc-400 hover:text-zinc-200"
                          }`}
                        >
                          Verify with Token
                        </button>
                        <button
                          type="button"
                          onClick={() => setLinkMode("manual")}
                          className={`rounded px-2.5 py-1 font-medium transition ${
                            linkMode === "manual"
                              ? "bg-zinc-800 text-zinc-100"
                              : "text-zinc-400 hover:text-zinc-200"
                          }`}
                        >
                          Enter User ID
                        </button>
                      </div>
                    </div>

                    <button
                      type="submit"
                      disabled={
                        linkBusy ||
                        (linkMode === "token"
                          ? !linkToken.trim()
                          : !linkUserId.trim())
                      }
                      className="inline-flex items-center gap-1.5 rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 transition hover:bg-white disabled:opacity-50"
                    >
                      {linkBusy ? (
                        <Loader2 className="h-3 w-3 animate-spin" />
                      ) : (
                        <Link2 className="h-3 w-3" />
                      )}
                      {linkBusy ? "Linking..." : "Link Account"}
                    </button>
                  </div>

                  {linkMode === "token" ? (
                    <div className="space-y-1">
                      <input
                        type="password"
                        required
                        value={linkToken}
                        onChange={(e) => setLinkToken(e.target.value)}
                        placeholder={
                          linkProvider === "github"
                            ? "GitHub PAT (ghp_...)"
                            : "Linear API key (lin_api_...)"
                        }
                        className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                      />
                      <p className="text-[10px] text-zinc-500">
                        Token is used once to fetch your immutable user ID and
                        is never stored.
                      </p>
                    </div>
                  ) : (
                    <div className="grid gap-2 sm:grid-cols-2">
                      <input
                        type="text"
                        required
                        value={linkUserId}
                        onChange={(e) => setLinkUserId(e.target.value)}
                        placeholder={
                          linkProvider === "github"
                            ? "Immutable GitHub User ID (e.g. 10482910)"
                            : "Immutable Linear User ID (UUID)"
                        }
                        className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                      />
                      <input
                        type="text"
                        value={linkHandle}
                        onChange={(e) => setLinkHandle(e.target.value)}
                        placeholder="@handle (optional)"
                        className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                      />
                    </div>
                  )}
                </form>
              )}
            </section>

            {/* Card 2: External Sync & Quarantine */}
            <section className="rounded-lg border border-zinc-800/90 bg-zinc-900/30 p-4 space-y-4">
              <div className="flex flex-wrap items-start justify-between gap-3">
                <div className="min-w-0 space-y-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <GitBranch className="h-4 w-4 shrink-0 text-sky-400" />
                    <h2 className="text-xs font-semibold text-zinc-100">
                      External Sync &amp; Quarantine
                    </h2>
                    <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.2 font-mono text-[10px] text-zinc-400">
                      {project.slug}
                    </span>
                  </div>
                  <p className="text-[11px] leading-relaxed text-zinc-400">
                    Connect GitHub repositories or Linear teams to mirror tasks
                    and enforce inbound prompt-injection air-gap policies per
                    connector.
                  </p>
                </div>

                {transport.createSyncConnector && (
                  <button
                    type="button"
                    onClick={() => setAddConnectorOpen((o) => !o)}
                    className="inline-flex shrink-0 items-center gap-1.5 rounded-md border border-zinc-700 bg-zinc-900 px-3 py-1.5 text-xs font-medium text-zinc-100 transition hover:border-zinc-600 hover:bg-zinc-800"
                  >
                    {addConnectorOpen ? (
                      <>
                        <X className="h-3.5 w-3.5" />
                        Close
                      </>
                    ) : (
                      <>
                        <Plus className="h-3.5 w-3.5 text-emerald-400" />
                        Add Connector
                      </>
                    )}
                  </button>
                )}
              </div>

              {/* Collapsible + Add Connector Form */}
              {addConnectorOpen && transport.createSyncConnector && (
                <form
                  onSubmit={handleCreateConnector}
                  className="rounded-lg border border-zinc-800 bg-zinc-950/70 p-3.5 space-y-3"
                >
                  <div className="grid gap-2.5 sm:grid-cols-3">
                    <div className="space-y-1">
                      <label className="text-[11px] text-zinc-400">
                        Provider
                      </label>
                      <select
                        value={connProvider}
                        onChange={(e) =>
                          setConnProvider(e.target.value as SyncProvider)
                        }
                        className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                      >
                        <option value="github">GitHub</option>
                        <option value="linear">Linear</option>
                      </select>
                    </div>
                    <div className="space-y-1">
                      <label className="text-[11px] text-zinc-400">
                        Connector Name
                      </label>
                      <input
                        type="text"
                        required
                        value={connName}
                        onChange={(e) => setConnName(e.target.value)}
                        placeholder={
                          connProvider === "github"
                            ? "Primary Repo"
                            : "Engineering Linear"
                        }
                        className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                      />
                    </div>
                    <div className="space-y-1">
                      <label className="text-[11px] text-zinc-400">
                        {connProvider === "github"
                          ? "Repository (owner/repo)"
                          : "Linear Team Key"}
                      </label>
                      {connProvider === "github" ? (
                        <input
                          type="text"
                          value={connRepo}
                          onChange={(e) => setConnRepo(e.target.value)}
                          placeholder="org/repo"
                          className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                        />
                      ) : (
                        <input
                          type="text"
                          value={connTeamKey}
                          onChange={(e) => setConnTeamKey(e.target.value)}
                          placeholder="ENG"
                          className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                        />
                      )}
                    </div>
                  </div>

                  <div className="grid gap-2.5 sm:grid-cols-2">
                    <div className="space-y-1">
                      <label className="text-[11px] text-zinc-400">
                        External Sync Trust
                      </label>
                      <select
                        value={connTrustPolicy}
                        onChange={(e) =>
                          setConnTrustPolicy(
                            e.target.value as InboundTrustPolicy,
                          )
                        }
                        className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                      >
                        <option value="project_members_only">
                          Project members only (Safe)
                        </option>
                        <option value="repo_collaborators">
                          Repo collaborators &amp; owners
                        </option>
                        <option value="outbound_only">
                          Outbound push only
                        </option>
                      </select>
                    </div>
                    <div className="space-y-1">
                      <label className="text-[11px] text-zinc-400">
                        API Token (optional)
                      </label>
                      <input
                        type="password"
                        value={connToken}
                        onChange={(e) => setConnToken(e.target.value)}
                        placeholder={
                          connProvider === "github"
                            ? "ghp_... (stored encrypted)"
                            : "lin_api_... (stored encrypted)"
                        }
                        className="w-full rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                      />
                    </div>
                  </div>

                  <div className="flex justify-end gap-2">
                    <button
                      type="button"
                      onClick={() => setAddConnectorOpen(false)}
                      className="rounded-md border border-zinc-800 px-3 py-1.5 text-xs text-zinc-400 hover:text-zinc-200"
                    >
                      Cancel
                    </button>
                    <button
                      type="submit"
                      disabled={connAddBusy || !connName.trim()}
                      className="inline-flex items-center gap-1.5 rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 transition hover:bg-white disabled:opacity-50"
                    >
                      {connAddBusy ? (
                        <Loader2 className="h-3 w-3 animate-spin" />
                      ) : (
                        <Plus className="h-3 w-3" />
                      )}
                      {connAddBusy ? "Adding..." : "Add Connector"}
                    </button>
                  </div>
                </form>
              )}

              {/* Connectors List */}
              <div className="space-y-2">
                <div className="text-[11px] font-medium uppercase tracking-wider text-zinc-500">
                  Configured Connectors ({connectors.length})
                </div>
                {connectorsLoading && connectors.length === 0 ? (
                  <div className="text-xs text-zinc-500">
                    Loading connectors...
                  </div>
                ) : connectors.length === 0 ? (
                  <div className="rounded-md border border-dashed border-zinc-800 bg-zinc-950/50 px-3.5 py-3 text-xs text-zinc-500">
                    No GitHub or Linear sync connectors configured for this
                    project yet. Click{" "}
                    <span className="font-medium text-zinc-300">
                      + Add Connector
                    </span>{" "}
                    to set up outbound mirroring or guarded inbound sync.
                  </div>
                ) : (
                  <div className="divide-y divide-zinc-800/80 overflow-hidden rounded-lg border border-zinc-800/90 bg-zinc-950/60">
                    {connectors.map((conn) => {
                      const target = connectorTargetLabel(conn);
                      const busy = connBusyId === conn.id;
                      return (
                        <div
                          key={conn.id}
                          className="flex flex-wrap items-center justify-between gap-3 px-3.5 py-2.5"
                        >
                          <div className="min-w-0 space-y-0.5">
                            <div className="flex flex-wrap items-center gap-2">
                              <span className="text-xs font-medium text-zinc-100">
                                {conn.name}
                              </span>
                              <span className="rounded border border-zinc-700/80 bg-zinc-900 px-1.5 py-0.2 font-mono text-[10px] text-zinc-200">
                                {providerDisplayName(conn.provider)}
                              </span>
                              {target && (
                                <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.2 font-mono text-[10px] text-sky-300">
                                  {target}
                                </span>
                              )}
                              {conn.has_secret && (
                                <span className="rounded border border-emerald-500/30 bg-emerald-500/10 px-1.5 py-0.2 text-[10px] text-emerald-300">
                                  token set
                                </span>
                              )}
                            </div>
                            <div className="text-[10px] text-zinc-500">
                              {conn.enabled ? "Active" : "Paused"} · updated{" "}
                              {formatRelativeTime(conn.updated_at_ms)}
                            </div>
                          </div>

                          <div className="flex flex-wrap items-center gap-2">
                            {transport.updateSyncConnectorPolicy && (
                              <>
                                <select
                                  aria-label={`Trust policy for ${conn.name}`}
                                  disabled={busy}
                                  value={conn.inbound_trust_policy}
                                  onChange={(e) =>
                                    void handleUpdateConnector(
                                      conn,
                                      e.target.value as InboundTrustPolicy,
                                      conn.enabled,
                                    )
                                  }
                                  className="rounded border border-zinc-800 bg-zinc-900 px-2 py-1 text-[11px] text-zinc-200 focus:border-zinc-600 focus:outline-none disabled:opacity-50"
                                >
                                  <option value="project_members_only">
                                    Project members only (Safe)
                                  </option>
                                  <option value="repo_collaborators">
                                    Repo collaborators &amp; owners
                                  </option>
                                  <option value="outbound_only">
                                    Outbound push only
                                  </option>
                                </select>
                                <ToggleSwitch
                                  checked={conn.enabled}
                                  disabled={busy}
                                  label={`Toggle ${conn.name} enabled`}
                                  onChange={(nextEnabled) =>
                                    void handleUpdateConnector(
                                      conn,
                                      conn.inbound_trust_policy,
                                      nextEnabled,
                                    )
                                  }
                                />
                              </>
                            )}
                            {transport.deleteSyncConnector && (
                              <button
                                type="button"
                                disabled={busy}
                                onClick={() => void handleDeleteConnector(conn)}
                                title={`Delete ${conn.name}`}
                                className="inline-flex items-center gap-1 rounded border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-400 transition hover:border-rose-500/40 hover:text-rose-300 disabled:opacity-50"
                              >
                                <Trash2 className="h-3 w-3" />
                                Delete
                              </button>
                            )}
                          </div>
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>

              {/* Quarantined Inbound Items */}
              <div className="space-y-2 border-t border-zinc-800/80 pt-3">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <span className="text-[11px] font-medium uppercase tracking-wider text-zinc-500">
                    Quarantined Inbound Items
                  </span>
                  {!quarantineLoading && pendingQuarantineItems.length === 0 && (
                    <span className="inline-flex items-center gap-1.5 rounded-full border border-emerald-500/30 bg-emerald-500/10 px-2.5 py-0.5 text-[11px] font-medium text-emerald-300">
                      <ShieldCheck className="h-3 w-3" />0 quarantined items —
                      air-gap clean
                    </span>
                  )}
                  {pendingQuarantineItems.length > 0 && (
                    <span className="inline-flex items-center gap-1 rounded-full border border-amber-500/40 bg-amber-500/10 px-2 py-0.5 font-mono text-[10px] font-medium text-amber-300">
                      <ShieldAlert className="h-3 w-3" />
                      {pendingQuarantineItems.length} pending human review
                    </span>
                  )}
                </div>

                {quarantineLoading && quarantineItems.length === 0 && (
                  <div className="text-xs text-zinc-500">
                    Checking quarantine queue...
                  </div>
                )}

                {pendingQuarantineItems.length > 0 && (
                  <div className="divide-y divide-zinc-800/80 overflow-hidden rounded-lg border border-amber-500/30 bg-zinc-950/70">
                    {pendingQuarantineItems.map((item) => {
                      const preview = quarantinePayloadPreview(item);
                      const busy = quarantineBusyId === item.id;
                      return (
                        <div
                          key={item.id}
                          className="flex flex-wrap items-start justify-between gap-3 px-3.5 py-3"
                        >
                          <div className="min-w-0 flex-1 space-y-1">
                            <div className="flex flex-wrap items-center gap-2">
                              <span className="font-mono text-xs font-medium text-zinc-100">
                                {item.external_author_handle
                                  ? `@${item.external_author_handle}`
                                  : "External author"}
                              </span>
                              <span className="rounded border border-zinc-800 bg-zinc-900 px-1.5 py-0.2 font-mono text-[10px] text-zinc-400">
                                ID: {item.external_author_id}
                              </span>
                              <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.2 font-mono text-[10px] text-zinc-400">
                                {item.payload_kind}
                              </span>
                              <span className="text-[10px] text-zinc-500">
                                {formatRelativeTime(item.created_at_ms)}
                              </span>
                            </div>

                            <div className="text-[11px] text-amber-300/90">
                              {item.reason}
                            </div>

                            {preview && (
                              <div className="rounded border border-zinc-800/80 bg-zinc-900/60 px-2.5 py-1.5 text-[11px] text-zinc-300">
                                {preview}
                              </div>
                            )}

                            {item.external_url && (
                              <div className="pt-0.5">
                                {isSafeHttpUrl(item.external_url) ? (
                                  <a
                                    href={item.external_url}
                                    target="_blank"
                                    rel="noreferrer"
                                    className="inline-flex items-center gap-1 break-all font-mono text-[10px] text-sky-400 hover:text-sky-300 hover:underline"
                                  >
                                    <ExternalLink className="h-2.5 w-2.5 shrink-0" />
                                    {item.external_url}
                                  </a>
                                ) : (
                                  <span className="break-all font-mono text-[10px] text-zinc-500">
                                    {item.external_url}
                                  </span>
                                )}
                              </div>
                            )}
                          </div>

                          {transport.decideSyncQuarantine && (
                            <div className="flex shrink-0 items-center gap-1.5">
                              <button
                                type="button"
                                disabled={busy}
                                onClick={() =>
                                  void handleDecideQuarantine(item, "promoted")
                                }
                                className="inline-flex items-center gap-1 rounded-md border border-emerald-500/40 bg-emerald-500/15 px-2.5 py-1 text-[11px] font-medium text-emerald-200 transition hover:bg-emerald-500/25 disabled:opacity-50"
                              >
                                <Check className="h-3 w-3" />
                                Approve
                              </button>
                              <button
                                type="button"
                                disabled={busy}
                                onClick={() =>
                                  void handleDecideQuarantine(item, "dismissed")
                                }
                                className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1 text-[11px] text-zinc-300 transition hover:border-rose-500/40 hover:text-rose-300 disabled:opacity-50"
                              >
                                <X className="h-3 w-3" />
                                Dismiss
                              </button>
                            </div>
                          )}
                        </div>
                      );
                    })}
                  </div>
                )}
              </div>
            </section>
          </div>
        )}

        {/* 3. MEMBERS & INVITES */}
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
                Manage logged-in CLI Machine Spawners (`est_e_`), active agent
                sessions (`est_a_`), and pre-minted CI/subagent tokens. Revoking
                a Machine Spawner cascade-kills all its child agent sessions and
                immediately closes their live SSE streams.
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
                  {activeCredentials.map((cred) => {
                    const isSpawner = cred.kind === "agent_spawner";
                    const activeChildren = isSpawner
                      ? (activeChildCountByParent.get(cred.id) ?? 0)
                      : 0;
                    const parentName = cred.parent_credential_id
                      ? credentialNameById.get(cred.parent_credential_id)
                      : undefined;
                    return (
                      <div
                        key={cred.id}
                        className={`flex flex-wrap items-center justify-between gap-3 px-4 py-2.5 ${
                          isSpawner
                            ? "border-l-2 border-l-emerald-400/80 bg-emerald-500/[0.04]"
                            : ""
                        }`}
                      >
                        <div className="min-w-0 space-y-1">
                          <div className="flex flex-wrap items-center gap-2">
                            {isSpawner && (
                              <Laptop className="h-3.5 w-3.5 shrink-0 text-emerald-400" />
                            )}
                            <span className="text-xs font-medium text-zinc-100">
                              {cred.name}
                            </span>
                            <span className="rounded border border-zinc-800 bg-zinc-950 px-1.5 py-0.2 font-mono text-[10px] text-zinc-300">
                              {cred.token_prefix}…
                            </span>
                            {isSpawner ? (
                              <>
                                <span className="rounded border border-emerald-500/40 bg-emerald-500/15 px-1.5 py-0.2 text-[10px] font-medium text-emerald-300">
                                  Machine Spawner
                                </span>
                                <span className="rounded border border-sky-500/35 bg-sky-500/10 px-1.5 py-0.2 font-mono text-[10px] text-sky-300 tabular-nums">
                                  {activeChildren} active agent session
                                  {activeChildren === 1 ? "" : "s"}
                                </span>
                              </>
                            ) : (
                              <span className="rounded border border-indigo-500/30 bg-indigo-500/10 px-1.5 py-0.2 font-mono text-[10px] text-indigo-300">
                                {cred.kind}
                              </span>
                            )}
                          </div>
                          <div className="flex flex-wrap items-center gap-2 text-[10px] text-zinc-500">
                            <span className="font-mono">
                              scopes: {cred.scopes.join(", ") || "none"}
                            </span>
                            {isSpawner && cred.policy_json && (
                              <span className="font-mono text-zinc-400">
                                · roles:{" "}
                                {cred.policy_json.allowed_roles.join(", ")} ·
                                pools:{" "}
                                {cred.policy_json.allowed_pools.join(", ")}
                              </span>
                            )}
                            {!isSpawner && parentName && (
                              <span className="font-mono text-sky-300/80">
                                · spawned by {parentName}
                              </span>
                            )}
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
                          {revokeBusyId === cred.id
                            ? "Revoking..."
                            : isSpawner
                              ? "Revoke Machine & Kill Sessions"
                              : "Revoke"}
                        </button>
                      </div>
                    );
                  })}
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

        {/* 6. DANGER ZONE (Delete Project) */}
        {section === "danger" && (
          <div className="space-y-5">
            <div className="border-b border-zinc-800/80 pb-3">
              <h1 className="flex items-center gap-2 text-sm font-medium text-rose-300">
                <AlertTriangle className="h-4 w-4 text-rose-400" />
                Danger Zone
              </h1>
              <p className="mt-0.5 text-xs text-zinc-500">
                Irreversible administrative actions for{" "}
                <span className="font-mono text-zinc-300">{project.name}</span>{" "}
                (<span className="font-mono text-zinc-400">{project.slug}</span>).
              </p>
            </div>

            <section className="rounded-lg border border-rose-500/35 bg-rose-950/20 p-4">
              <div className="flex flex-wrap items-start justify-between gap-4">
                <div className="space-y-1">
                  <div className="text-xs font-semibold text-rose-200">
                    Delete Project
                  </div>
                  <p className="max-w-xl text-[11px] leading-relaxed text-zinc-400">
                    Permanently deletes{" "}
                    <span className="font-mono text-zinc-200">
                      {project.name}
                    </span>{" "}
                    along with its milestones, epics, tasks, questions,
                    decisions, rooms, event log, and revokes all active agent
                    sessions for this project. Local git files on disk are never
                    touched.
                  </p>
                </div>
                <button
                  type="button"
                  onClick={() => {
                    setDeleteConfirmSlug("");
                    setDeleteDialogOpen(true);
                  }}
                  className="inline-flex shrink-0 items-center gap-1.5 rounded-md border border-rose-500/50 bg-rose-600/20 px-3 py-1.5 text-xs font-medium text-rose-200 transition hover:bg-rose-600/35 hover:text-white"
                >
                  <Trash2 className="h-3.5 w-3.5" />
                  Delete Project
                </button>
              </div>
            </section>
          </div>
        )}
      </div>

      {/* DELETE PROJECT CONFIRMATION DIALOG */}
      {deleteDialogOpen && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/75 px-4 backdrop-blur-xs">
          <div className="w-full max-w-md rounded-xl border border-rose-500/40 bg-zinc-950 p-5 shadow-2xl space-y-4">
            <div className="flex items-center justify-between">
              <span className="flex items-center gap-2 text-sm font-medium text-rose-200">
                <AlertTriangle className="h-4 w-4 text-rose-400" />
                Delete Project Permanently
              </span>
              <button
                type="button"
                disabled={deleteBusy}
                onClick={() => setDeleteDialogOpen(false)}
                className="rounded p-1 text-zinc-500 hover:bg-zinc-900 hover:text-zinc-200"
              >
                <X className="h-4 w-4" />
              </button>
            </div>

            <p className="text-xs leading-relaxed text-zinc-400">
              This will permanently remove{" "}
              <span className="font-medium text-zinc-100">{project.name}</span>{" "}
              and revoke all project agent credentials. Type{" "}
              <code className="rounded border border-zinc-800 bg-zinc-900 px-1.5 py-0.5 font-mono text-[11px] text-rose-300">
                {project.slug}
              </code>{" "}
              to confirm.
            </p>

            <form
              onSubmit={async (e) => {
                e.preventDefault();
                if (deleteConfirmSlug.trim() !== project.slug) return;
                setDeleteBusy(true);
                setError(null);
                try {
                  await transport.deleteProject(project.id);
                  setDeleteDialogOpen(false);
                  if (onProjectDeleted) {
                    await onProjectDeleted(project.id);
                  } else {
                    await onRefresh();
                  }
                } catch (err) {
                  setError(
                    err instanceof Error
                      ? err.message
                      : "Failed to delete project",
                  );
                  setDeleteDialogOpen(false);
                } finally {
                  setDeleteBusy(false);
                }
              }}
              className="space-y-3"
            >
              <input
                type="text"
                autoFocus
                required
                value={deleteConfirmSlug}
                onChange={(e) => setDeleteConfirmSlug(e.target.value)}
                placeholder={project.slug}
                className="w-full rounded-lg border border-zinc-800 bg-zinc-900 px-3 py-2 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-rose-500/60 focus:outline-none"
              />
              <div className="flex justify-end gap-2">
                <button
                  type="button"
                  disabled={deleteBusy}
                  onClick={() => setDeleteDialogOpen(false)}
                  className="rounded-lg border border-zinc-800 px-3 py-1.5 text-xs text-zinc-300 hover:bg-zinc-900"
                >
                  Cancel
                </button>
                <button
                  type="submit"
                  disabled={
                    deleteBusy || deleteConfirmSlug.trim() !== project.slug
                  }
                  className="inline-flex items-center gap-1.5 rounded-lg bg-rose-600 px-3.5 py-1.5 text-xs font-medium text-white transition hover:bg-rose-500 disabled:opacity-40"
                >
                  {deleteBusy ? (
                    <Loader2 className="h-3.5 w-3.5 animate-spin" />
                  ) : (
                    <Trash2 className="h-3.5 w-3.5" />
                  )}
                  {deleteBusy ? "Deleting..." : "Delete Project"}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}
    </div>
  );
}
