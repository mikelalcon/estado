import { useCallback, useEffect, useState } from "react";
import {
  AlertTriangle,
  Check,
  CheckCircle2,
  Copy,
  Fingerprint,
  KeyRound,
  Laptop,
  Link2,
  Loader2,
  Plus,
  QrCode,
  RefreshCw,
  Server,
  Terminal,
  Trash2,
  Unlink,
  UserPlus,
} from "lucide-react";
import { formatRelativeTime } from "../lib/workflow";
import type { EstadoTransport } from "../transport/types";
import type {
  CreateInviteResponse,
  CredentialRecord,
  ExternalIdentity,
  PasskeySummary,
  Principal,
  Project,
  ProjectRole,
  ServerRole,
} from "../types/estado";

export type InstanceSettingsSection =
  | "credentials"
  | "accounts"
  | "invites"
  | "security";

interface InstanceSettingsViewProps {
  transport: EstadoTransport;
  currentPrincipal: Principal;
  serverRole: ServerRole;
  projects: Project[];
  initialSection?: InstanceSettingsSection;
  onOpenPairModal?: () => void;
  onRefresh: () => Promise<void>;
}

function providerDisplayName(provider: string): string {
  if (provider === "github") return "GitHub";
  if (provider === "linear") return "Linear";
  return provider;
}

export function InstanceSettingsView({
  transport,
  currentPrincipal,
  serverRole,
  projects,
  initialSection = "credentials",
  onOpenPairModal,
  onRefresh,
}: InstanceSettingsViewProps) {
  const [section, setSection] =
    useState<InstanceSettingsSection>(initialSection);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [copiedKey, setCopiedKey] = useState<string | null>(null);

  // Credentials & Tokens
  const [credentials, setCredentials] = useState<CredentialRecord[]>([]);
  const [credsLoading, setCredsLoading] = useState(false);
  const [patName, setPatName] = useState("");
  const [patProjectId, setPatProjectId] = useState<string>("");
  const [patSubagentRo, setPatSubagentRo] = useState(false);
  const [mintBusy, setMintBusy] = useState(false);
  const [mintedToken, setMintedToken] = useState<{
    label: string;
    token: string;
  } | null>(null);
  const [revokeBusyId, setRevokeBusyId] = useState<string | null>(null);

  // Linked External Accounts
  const [identities, setIdentities] = useState<ExternalIdentity[]>([]);
  const [identitiesLoading, setIdentitiesLoading] = useState(false);
  const [linkProvider, setLinkProvider] = useState<"github" | "linear">(
    "github",
  );
  const [linkMode, setLinkMode] = useState<"token" | "manual">("token");
  const [linkToken, setLinkToken] = useState("");
  const [linkUserId, setLinkUserId] = useState("");
  const [linkHandle, setLinkHandle] = useState("");
  const [linkBusy, setLinkBusy] = useState(false);
  const [unlinkBusyId, setUnlinkBusyId] = useState<string | null>(null);
  const [ghCliAvailable, setGhCliAvailable] = useState(false);
  const [ghCliBusy, setGhCliBusy] = useState(false);

  // Team Invites (instance-level)
  const [inviteHandle, setInviteHandle] = useState("");
  const [inviteServerRole, setInviteServerRole] = useState<ServerRole>("user");
  const [inviteProjectId, setInviteProjectId] = useState<string>(
    projects[0]?.id ?? "",
  );
  const [inviteProjectRole, setInviteProjectRole] =
    useState<ProjectRole>("member");
  const [inviteBusy, setInviteBusy] = useState(false);
  const [createdInvite, setCreatedInvite] =
    useState<CreateInviteResponse | null>(null);

  // Passkeys
  const [passkeys, setPasskeys] = useState<PasskeySummary[]>([]);
  const [passkeysLoading, setPasskeysLoading] = useState(false);
  const [passkeyBusyId, setPasskeyBusyId] = useState<string | null>(null);

  useEffect(() => {
    setSection(initialSection);
  }, [initialSection]);

  const copyText = async (key: string, value: string) => {
    try {
      await navigator.clipboard.writeText(value);
      setCopiedKey(key);
      setTimeout(() => setCopiedKey(null), 1800);
    } catch {
      setError("Could not access clipboard.");
    }
  };

  const loadCredentials = useCallback(async () => {
    setCredsLoading(true);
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
    if (!transport.listMyIdentities) {
      setIdentities([]);
      return;
    }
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

  const loadPasskeys = useCallback(async () => {
    if (!transport.listPasskeys) {
      setPasskeys([]);
      return;
    }
    setPasskeysLoading(true);
    try {
      const list = await transport.listPasskeys();
      setPasskeys(list);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to load passkeys");
    } finally {
      setPasskeysLoading(false);
    }
  }, [transport]);

  useEffect(() => {
    if (section === "credentials") void loadCredentials();
    if (section === "accounts") void loadIdentities();
    if (section === "security") void loadPasskeys();
  }, [section, loadCredentials, loadIdentities, loadPasskeys]);

  const handleMintPat = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!patName.trim()) return;
    setMintBusy(true);
    setError(null);
    setNotice(null);
    try {
      const res = await transport.mintAgentPat({
        name: patName.trim(),
        project_id: patProjectId || undefined,
        subagent_ro: patSubagentRo,
      });
      setMintedToken({ label: res.credential.name, token: res.token });
      setPatName("");
      await loadCredentials();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to mint token");
    } finally {
      setMintBusy(false);
    }
  };

  const handleRevokeCredential = async (cred: CredentialRecord) => {
    const isSpawner = cred.kind === "agent_spawner";
    const childCount = isSpawner
      ? activeCredentials.filter((c) => c.parent_credential_id === cred.id)
          .length
      : 0;
    const prompt = isSpawner
      ? `Revoke machine "${cred.name}"? This will immediately revoke ${childCount} child agent session${childCount === 1 ? "" : "s"} and close their live SSE streams.`
      : `Revoke credential "${cred.name}"?`;
    if (!window.confirm(prompt)) return;

    setRevokeBusyId(cred.id);
    setError(null);
    setNotice(null);
    try {
      const res = await transport.revokeCredential(cred.id);
      await loadCredentials();
      await onRefresh();
      setNotice(
        `Revoked "${cred.name}" (${res.closed_streams ?? 0} live SSE stream${res.closed_streams === 1 ? "" : "s"} closed).`,
      );
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to revoke credential",
      );
    } finally {
      setRevokeBusyId(null);
    }
  };

  const handleLinkIdentity = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!transport.linkExternalIdentity) return;
    setLinkBusy(true);
    setError(null);
    setNotice(null);
    try {
      if (linkMode === "token") {
        if (!linkToken.trim()) return;
        await transport.linkExternalIdentity({
          provider: linkProvider,
          token: linkToken.trim(),
        });
        setLinkToken("");
      } else {
        if (!linkUserId.trim()) return;
        await transport.linkExternalIdentity({
          provider: linkProvider,
          external_user_id: linkUserId.trim(),
          external_handle: linkHandle.trim() || undefined,
        });
        setLinkUserId("");
        setLinkHandle("");
      }
      await loadIdentities();
      setNotice(`Linked ${providerDisplayName(linkProvider)} account.`);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to link account");
    } finally {
      setLinkBusy(false);
    }
  };

  const handleLinkGithubViaCli = async () => {
    if (!transport.linkGithubViaCli) return;
    setGhCliBusy(true);
    setError(null);
    setNotice(null);
    try {
      await transport.linkGithubViaCli();
      await loadIdentities();
      setNotice("Linked GitHub account via gh CLI.");
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to link via gh CLI",
      );
    } finally {
      setGhCliBusy(false);
    }
  };

  const handleUnlinkIdentity = async (ident: ExternalIdentity) => {
    if (!transport.unlinkExternalIdentity) return;
    if (
      !window.confirm(
        `Unlink ${providerDisplayName(ident.provider)} account ${ident.external_handle ? `@${ident.external_handle}` : ident.external_user_id}?`,
      )
    ) {
      return;
    }
    setUnlinkBusyId(ident.id);
    setError(null);
    setNotice(null);
    try {
      await transport.unlinkExternalIdentity(ident.id);
      await loadIdentities();
      setNotice(`Unlinked ${providerDisplayName(ident.provider)} account.`);
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to unlink account",
      );
    } finally {
      setUnlinkBusyId(null);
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
        project_id: inviteProjectId || undefined,
        project_role: inviteProjectId ? inviteProjectRole : undefined,
        suggested_handle: inviteHandle.trim() || undefined,
      });
      setCreatedInvite(res);
      setInviteHandle("");
      setNotice(
        "Single-use invite link created — copy and share it with your teammate.",
      );
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to create invite");
    } finally {
      setInviteBusy(false);
    }
  };

  const handleDeletePasskey = async (pk: PasskeySummary) => {
    if (!transport.deletePasskey) return;
    if (!window.confirm(`Remove passkey "${pk.name}"?`)) return;
    setPasskeyBusyId(pk.credential_id_b64);
    setError(null);
    setNotice(null);
    try {
      await transport.deletePasskey(pk.credential_id_b64);
      await loadPasskeys();
      setNotice(`Removed passkey "${pk.name}".`);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to remove passkey");
    } finally {
      setPasskeyBusyId(null);
    }
  };

  const activeCredentials = credentials.filter((c) => !c.revoked_at_ms);
  const revokedCredentials = credentials.filter((c) =>
    Boolean(c.revoked_at_ms),
  );
  const activeChildCountByParent = activeCredentials.reduce((acc, cred) => {
    if (cred.parent_credential_id) {
      acc.set(
        cred.parent_credential_id,
        (acc.get(cred.parent_credential_id) ?? 0) + 1,
      );
    }
    return acc;
  }, new Map<string, number>());
  const credentialNameById = new Map(credentials.map((c) => [c.id, c.name]));

  const subTabs: Array<{
    key: InstanceSettingsSection;
    label: string;
    icon: typeof KeyRound;
  }> = [
    { key: "credentials", label: "Credentials & Tokens", icon: KeyRound },
    { key: "accounts", label: "Linked Accounts", icon: Link2 },
    { key: "invites", label: "Team Invites", icon: UserPlus },
    { key: "security", label: "Passkeys & Pairing", icon: Fingerprint },
  ];

  const loginUrl =
    typeof window !== "undefined" ? window.location.origin : "https://estado.example.com";

  return (
    <div className="flex h-full min-h-0 w-full flex-col overflow-hidden md:flex-row">
      {/* Left Sub-Tabs Rail */}
      <aside className="flex shrink-0 flex-row gap-1 overflow-x-auto border-b border-zinc-800/80 bg-zinc-950/80 p-2.5 md:w-56 md:flex-col md:border-b-0 md:border-r">
        <div className="hidden px-2 pb-2 pt-1 md:block">
          <div className="flex items-center gap-1.5 text-xs font-semibold text-zinc-100">
            <Server className="h-3.5 w-3.5 text-indigo-400" />
            Instance &amp; Account
          </div>
          <div className="mt-0.5 truncate font-mono text-[10px] text-zinc-500">
            @{currentPrincipal.handle} · {serverRole}
          </div>
        </div>
        {subTabs.map((t) => {
          const Icon = t.icon;
          const active = section === t.key;
          return (
            <button
              key={t.key}
              type="button"
              onClick={() => {
                setSection(t.key);
                setError(null);
                setNotice(null);
              }}
              className={`flex shrink-0 items-center gap-2 rounded-md px-2.5 py-1.5 text-xs font-medium transition md:w-full ${
                active
                  ? "bg-zinc-800/90 text-zinc-100"
                  : "text-zinc-400 hover:bg-zinc-900 hover:text-zinc-200"
              }`}
            >
              <Icon className="h-3.5 w-3.5 shrink-0" />
              <span>{t.label}</span>
            </button>
          );
        })}
      </aside>

      {/* Main Content */}
      <div className="min-h-0 flex-1 overflow-y-auto px-5 py-5">
        <div className="mx-auto max-w-4xl space-y-5">
          {error && (
            <div className="flex items-center gap-2 rounded-lg border border-rose-500/35 bg-rose-500/10 px-3.5 py-2.5 text-xs text-rose-200">
              <AlertTriangle className="h-4 w-4 shrink-0 text-rose-400" />
              <span>{error}</span>
            </div>
          )}
          {notice && (
            <div className="flex items-center gap-2 rounded-lg border border-emerald-500/35 bg-emerald-500/10 px-3.5 py-2.5 text-xs text-emerald-200">
              <CheckCircle2 className="h-4 w-4 shrink-0 text-emerald-400" />
              <span>{notice}</span>
            </div>
          )}

          {/* 1. CREDENTIALS & TOKENS */}
          {section === "credentials" && (
            <div className="space-y-5">
              <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-800/80 pb-3">
                <div>
                  <h1 className="text-sm font-medium text-zinc-100">
                    Credentials &amp; Agent Tokens
                  </h1>
                  <p className="mt-0.5 text-xs text-zinc-500">
                    Manage your logged-in CLI Machine Spawners (
                    <span className="font-mono text-zinc-400">est_e_</span>),
                    active agent sessions (
                    <span className="font-mono text-zinc-400">est_a_</span>),
                    and pre-minted CI/subagent tokens across this instance.
                  </p>
                </div>
                <button
                  type="button"
                  onClick={() => void loadCredentials()}
                  className="inline-flex items-center gap-1.5 rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-300 transition hover:border-zinc-700 hover:text-zinc-100"
                >
                  <RefreshCw className="h-3 w-3" />
                  Refresh
                </button>
              </div>

              {mintedToken && (
                <div className="space-y-2 rounded-lg border border-emerald-500/40 bg-emerald-500/[0.07] p-3.5">
                  <div className="flex flex-wrap items-center justify-between gap-2">
                    <div className="text-xs font-medium text-emerald-200">
                      Minted one-time token for{" "}
                      <span className="font-mono">{mintedToken.label}</span>{" "}
                      (save now — shown once)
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
                            `export ESTADO_AGENT_TOKEN=${mintedToken.token}`,
                          )
                        }
                        className="inline-flex items-center gap-1 rounded border border-zinc-700 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-200 hover:bg-zinc-900"
                      >
                        {copiedKey === "pat_export"
                          ? "Copied export"
                          : "Copy export"}
                      </button>
                    </div>
                  </div>
                  <div className="break-all rounded border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-[11px] text-emerald-300">
                    {mintedToken.token}
                  </div>
                </div>
              )}

              <form
                onSubmit={handleMintPat}
                className="space-y-3 rounded-lg border border-zinc-800/90 bg-zinc-900/30 p-4"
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
                    placeholder="Token name (e.g. ci-runner, review-subagent)"
                    className="min-w-[200px] flex-1 rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                  />
                  <select
                    aria-label="Scope to project"
                    value={patProjectId}
                    onChange={(e) => setPatProjectId(e.target.value)}
                    className="rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-200 focus:border-zinc-600 focus:outline-none"
                  >
                    <option value="">All projects</option>
                    {projects.map((p) => (
                      <option key={p.id} value={p.id}>
                        Only {p.name} ({p.slug})
                      </option>
                    ))}
                  </select>
                  <label className="flex cursor-pointer items-center gap-1.5 text-xs text-zinc-300">
                    <input
                      type="checkbox"
                      checked={patSubagentRo}
                      onChange={(e) => setPatSubagentRo(e.target.checked)}
                    />
                    Read-only (subagent_ro)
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

          {/* 2. LINKED ACCOUNTS */}
          {section === "accounts" && (
            <div className="space-y-5">
              <div className="flex flex-wrap items-center justify-between gap-2 border-b border-zinc-800/80 pb-3">
                <div>
                  <h1 className="text-sm font-medium text-zinc-100">
                    Linked Accounts (GitHub / Linear)
                  </h1>
                  <p className="mt-0.5 text-xs text-zinc-500">
                    Account-wide external identities for{" "}
                    <span className="font-mono text-zinc-300">
                      @{currentPrincipal.handle}
                    </span>
                    . Used across all projects so inbound sync recognizes your
                    external edits.
                  </p>
                </div>
                <div className="flex items-center gap-2">
                  {ghCliAvailable && transport.linkGithubViaCli && (
                    <button
                      type="button"
                      disabled={ghCliBusy}
                      onClick={() => void handleLinkGithubViaCli()}
                      className="inline-flex items-center gap-1.5 rounded-md border border-emerald-500/40 bg-emerald-500/15 px-3 py-1.5 text-xs font-medium text-emerald-200 transition hover:bg-emerald-500/25 disabled:opacity-50"
                    >
                      {ghCliBusy ? (
                        <Loader2 className="h-3.5 w-3.5 animate-spin" />
                      ) : (
                        <Terminal className="h-3.5 w-3.5 text-emerald-400" />
                      )}
                      {ghCliBusy ? "Linking..." : "Link GitHub via gh CLI"}
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={() => void loadIdentities()}
                    className="inline-flex items-center gap-1.5 rounded-md border border-zinc-800 bg-zinc-900 px-2.5 py-1.5 text-xs text-zinc-300 transition hover:border-zinc-700 hover:text-zinc-100"
                  >
                    <RefreshCw className="h-3 w-3" />
                    Refresh
                  </button>
                </div>
              </div>

              {identitiesLoading && identities.length === 0 ? (
                <div className="text-xs text-zinc-500">
                  Loading linked accounts...
                </div>
              ) : identities.length === 0 ? (
                <div className="rounded-md border border-dashed border-zinc-800 bg-zinc-950/50 px-3.5 py-4 text-xs text-zinc-500">
                  No external accounts linked yet. Link your GitHub or Linear
                  account below so project sync connectors trust your edits.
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

              {transport.linkExternalIdentity && (
                <form
                  onSubmit={handleLinkIdentity}
                  className="space-y-2.5 rounded-lg border border-zinc-800/80 bg-zinc-900/30 p-4"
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
                        className="rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                      >
                        <option value="github">GitHub</option>
                        <option value="linear">Linear</option>
                      </select>

                      <div className="inline-flex rounded-md border border-zinc-800 bg-zinc-950 p-0.5 text-[11px]">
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
                        className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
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
                        className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                      />
                      <input
                        type="text"
                        value={linkHandle}
                        onChange={(e) => setLinkHandle(e.target.value)}
                        placeholder="@handle (optional)"
                        className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 placeholder-zinc-600 focus:border-zinc-600 focus:outline-none"
                      />
                    </div>
                  )}
                </form>
              )}
            </div>
          )}

          {/* 3. TEAM INVITES (INSTANCE-WIDE) */}
          {section === "invites" && (
            <div className="space-y-5">
              <div className="border-b border-zinc-800/80 pb-3">
                <h1 className="text-sm font-medium text-zinc-100">
                  Team Invites
                </h1>
                <p className="mt-0.5 text-xs text-zinc-500">
                  Mint single-use invite links to onboard teammates onto this
                  Estado server (and optionally grant initial membership in a
                  project).
                </p>
              </div>

              <section className="space-y-3 rounded-lg border border-zinc-800/90 bg-zinc-900/30 p-4">
                <div className="flex items-center gap-2 text-xs font-medium text-zinc-100">
                  <UserPlus className="h-3.5 w-3.5 text-emerald-400" />
                  Create Instance Invite Link
                </div>
                <form
                  onSubmit={handleCreateInvite}
                  className="grid gap-3 sm:grid-cols-2 lg:grid-cols-5"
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
                  <div className="space-y-1">
                    <label className="text-[11px] text-zinc-400">
                      Initial Project (optional)
                    </label>
                    <select
                      value={inviteProjectId}
                      onChange={(e) => setInviteProjectId(e.target.value)}
                      className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none"
                    >
                      <option value="">None (server only)</option>
                      {projects.map((p) => (
                        <option key={p.id} value={p.id}>
                          {p.name} ({p.slug})
                        </option>
                      ))}
                    </select>
                  </div>
                  <div className="space-y-1">
                    <label className="text-[11px] text-zinc-400">
                      Project Role
                    </label>
                    <select
                      disabled={!inviteProjectId}
                      value={inviteProjectRole}
                      onChange={(e) =>
                        setInviteProjectRole(e.target.value as ProjectRole)
                      }
                      className="w-full rounded-md border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-xs text-zinc-100 focus:border-zinc-600 focus:outline-none disabled:opacity-40"
                    >
                      <option value="project_admin">project_admin</option>
                      <option value="member">member</option>
                      <option value="viewer">viewer</option>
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
                  <div className="space-y-2 rounded-md border border-emerald-500/35 bg-emerald-500/[0.06] p-3">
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

          {/* 4. PASSKEYS & DEVICE PAIRING */}
          {section === "security" && (
            <div className="space-y-5">
              <div className="border-b border-zinc-800/80 pb-3">
                <h1 className="text-sm font-medium text-zinc-100">
                  Passkeys &amp; Device Pairing
                </h1>
                <p className="mt-0.5 text-xs text-zinc-500">
                  Manage WebAuthn passkeys, pair your mobile device via QR code,
                  or connect a workstation CLI for BYOA agents.
                </p>
              </div>

              <section className="space-y-3 rounded-lg border border-zinc-800/90 bg-zinc-900/30 p-4">
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <div className="flex items-center gap-2 text-xs font-medium text-zinc-100">
                    <Fingerprint className="h-4 w-4 text-indigo-400" />
                    Registered Passkeys ({passkeys.length})
                  </div>
                  <button
                    type="button"
                    onClick={() => void loadPasskeys()}
                    className="inline-flex items-center gap-1 rounded-md border border-zinc-800 bg-zinc-950 px-2 py-1 text-[11px] text-zinc-300 hover:border-zinc-700"
                  >
                    <RefreshCw className="h-3 w-3" />
                    Refresh
                  </button>
                </div>

                {passkeysLoading ? (
                  <div className="text-xs text-zinc-500">
                    Loading passkeys...
                  </div>
                ) : passkeys.length === 0 ? (
                  <div className="rounded-md border border-dashed border-zinc-800 bg-zinc-950/50 px-3.5 py-3 text-xs text-zinc-500">
                    No passkeys registered for @{currentPrincipal.handle} yet.
                  </div>
                ) : (
                  <div className="divide-y divide-zinc-800/80 overflow-hidden rounded-lg border border-zinc-800/90 bg-zinc-950/60">
                    {passkeys.map((pk) => (
                      <div
                        key={pk.credential_id_b64}
                        className="flex flex-wrap items-center justify-between gap-3 px-3.5 py-2.5"
                      >
                        <div className="space-y-0.5">
                          <div className="text-xs font-medium text-zinc-100">
                            {pk.name}
                          </div>
                          <div className="text-[10px] text-zinc-500">
                            added {formatRelativeTime(pk.created_at_ms)}
                            {pk.last_used_at_ms
                              ? ` · last used ${formatRelativeTime(pk.last_used_at_ms)}`
                              : ""}
                          </div>
                        </div>
                        {transport.deletePasskey && (
                          <button
                            type="button"
                            disabled={passkeyBusyId === pk.credential_id_b64}
                            onClick={() => void handleDeletePasskey(pk)}
                            className="inline-flex items-center gap-1 rounded-md border border-rose-500/35 bg-rose-500/10 px-2.5 py-1 text-[11px] text-rose-200 hover:bg-rose-500/20 disabled:opacity-50"
                          >
                            <Trash2 className="h-3 w-3" />
                            Remove
                          </button>
                        )}
                      </div>
                    ))}
                  </div>
                )}
              </section>

              <div className="grid gap-4 md:grid-cols-2">
                {transport.capabilities.canGeneratePairCode && onOpenPairModal && (
                  <section className="flex flex-col justify-between gap-3 rounded-lg border border-zinc-800/90 bg-zinc-900/30 p-4">
                    <div className="space-y-1">
                      <div className="flex items-center gap-2 text-xs font-medium text-zinc-100">
                        <QrCode className="h-4 w-4 text-emerald-400" />
                        Pair Mobile Device
                      </div>
                      <p className="text-[11px] text-zinc-400">
                        Generate a single-use 5-minute QR code to sign in from
                        the Estado Android/mobile app.
                      </p>
                    </div>
                    <div>
                      <button
                        type="button"
                        onClick={onOpenPairModal}
                        className="inline-flex items-center gap-1.5 rounded-md bg-zinc-100 px-3 py-1.5 text-xs font-medium text-zinc-950 hover:bg-white"
                      >
                        <QrCode className="h-3.5 w-3.5" />
                        Show Pairing QR
                      </button>
                    </div>
                  </section>
                )}

                <section className="space-y-2 rounded-lg border border-zinc-800/90 bg-zinc-900/30 p-4">
                  <div className="flex items-center gap-2 text-xs font-medium text-zinc-100">
                    <Terminal className="h-4 w-4 text-sky-400" />
                    Connect Workstation CLI (BYOA)
                  </div>
                  <p className="text-[11px] text-zinc-400">
                    Log in a machine once to enroll scoped agent sessions for
                    Agy, Claude Code, or Codex:
                  </p>
                  <div className="flex items-center justify-between gap-2 rounded border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 font-mono text-[11px] text-zinc-200">
                    <span className="truncate">estado login {loginUrl}</span>
                    <button
                      type="button"
                      onClick={() =>
                        void copyText("cli_login", `estado login ${loginUrl}`)
                      }
                      className="shrink-0 rounded border border-zinc-800 px-1.5 py-0.5 text-[10px] text-zinc-400 hover:text-zinc-100"
                    >
                      {copiedKey === "cli_login" ? "Copied" : "Copy"}
                    </button>
                  </div>
                </section>
              </div>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
