import type {
  AgentRoleProfile,
  AgentRosterEntry,
  AgentTelemetry,
  Approval,
  ApprovalVerdict,
  ApproveArtifactInput,
  ApproveArtifactResponse,
  Artifact,
  ArtifactDetail,
  AuthMeResponse,
  AuthProvidersResponse,
  CalmInboxResponse,
  CodeMode,
  CreateArtifactInput,
  CreateInviteResponse,
  CreatePairResponse,
  CredentialRecord,
  Decision,
  DecisionStatus,
  DeliveryMode,
  DeviceCodeInfo,
  EntityKind,
  Epic,
  EventEnvelope,
  ExternalIdentitiesResponse,
  ExternalIdentity,
  FolderInspectResponse,
  HarnessPresetInfo,
  ImportV1Options,
  InboundTrustPolicy,
  InboxItem,
  InboxTier,
  InsightReport,
  InvitePreviewResponse,
  JoinAgentResponse,
  ListArtifactsOpts,
  Message,
  Milestone,
  MintAgentTokenResponse,
  PasskeySummary,
  PickHistoryEntry,
  PolicyLayer,
  PoolMode,
  Project,
  ProjectConnector,
  ProjectHarnessResponse,
  ProjectMembership,
  ProjectOverviewResponse,
  ProjectRole,
  PromoteInsightRecommendationResponse,
  PutHarnessLayerResponse,
  QuarantineItem,
  Question,
  RevokeCredentialResponse,
  Room,
  RunAnalystResponse,
  SearchHit,
  ServerRole,
  SpawnerPolicy,
  SyncProvider,
  Task,
  TaskSize,
  TaskStatus,
  Thread,
  ThreadSubscription,
  UpdateArtifactInput,
  V1ImportSummary,
} from "../types/estado";

export type AuthMethod =
  | "local_auto"
  | "oauth_github"
  | "oauth_google"
  | "passkey"
  | "invite"
  | "qr_pair"
  | "device_code";

export interface ClientCapabilities {
  multiServer: boolean;
  canConnectRemoteServer: boolean;
  canGeneratePairCode: boolean;
  nativeVoice: boolean;
  pushNotifications: boolean;
  offlineQueue: boolean;
  authMethods: AuthMethod[];
}

export interface ServerProfile {
  id: string;
  name: string;
  baseUrl: string;
  token: string;
  principalHandle: string;
  lastConnectedMs: number;
  /** Pinned self-signed TLS cert SHA-256 fingerprint (64 hex chars) for LAN servers. */
  tlsSha256?: string;
  /** Ordered candidate server base URLs (e.g. LAN IP + Tailscale IP) for failover. */
  addrs?: string[];
}

export interface DiscoveredLanServer {
  addr: string;
  baseUrl: string;
  addrs?: string[];
  name?: string;
}

export type ConnectionState = "connected" | "reconnecting" | "offline" | "demo";

export interface StreamEvent {
  type: "inbox_item" | "inbox_cleared" | "revoked" | "connected" | "reconnecting";
  item?: InboxItem;
  clearedIds?: string[];
  serverId?: string;
}

export interface EstadoTransport {
  readonly capabilities: ClientCapabilities;
  readonly isDemo?: boolean;

  // Connection & Offline Outbox state
  getConnectionState(): ConnectionState;
  getPendingOutboxCount(): number;
  subscribeStatus(listener: () => void): () => void;
  flushOutbox(): Promise<number>;

  // Multi-server management (active when capabilities.multiServer === true)
  listServers?(): ServerProfile[];
  getActiveServerId?(): string | null;
  setActiveServer?(serverId: string | null): void;
  pairRemoteServer?(input: {
    baseUrl: string;
    code: string;
    name?: string;
    deviceName?: string;
    tlsSha256?: string;
    addrs?: string[];
  }): Promise<ServerProfile>;
  removeServer?(serverId: string): void;
  getAggregatedInbox?(): Promise<CalmInboxResponse>;
  discoverLanServer?(fingerprint: string): Promise<DiscoveredLanServer | null>;
  setTrayBadge?(count: number): Promise<void>;
  canScanQr?(): Promise<boolean>;
  scanQrCode?(): Promise<string | null>;
  exchangePairingCode?(
    scannedOrCode: string,
    opts?: { baseUrl?: string; name?: string; deviceName?: string },
  ): Promise<ServerProfile>;

  // Auth & Onboarding
  getAuthProviders(): Promise<AuthProvidersResponse>;
  getAuthMe(): Promise<AuthMeResponse | null>;
  localBootstrap(input?: {
    handle?: string;
    display_name?: string;
    secret?: string;
  }): Promise<AuthMeResponse>;
  logout(): Promise<void>;
  createPairingCode(deviceName?: string): Promise<CreatePairResponse>;
  previewInvite(token: string): Promise<InvitePreviewResponse>;
  acceptInvite(input: {
    token: string;
    handle?: string;
    display_name?: string;
  }): Promise<AuthMeResponse>;
  getOAuthStartUrl(provider: "github" | "google", redirectTo?: string): string;
  loginWithPasskey(handle?: string): Promise<AuthMeResponse>;
  getDeviceCodeInfo?(userCode: string): Promise<DeviceCodeInfo>;
  approveDeviceCode?(input: {
    user_code: string;
    approve: boolean;
    policy?: SpawnerPolicy;
  }): Promise<{ status: string; user_code: string }>;

  // Projects & Overview
  listProjects(): Promise<Project[]>;
  inspectFolder?(path: string): Promise<FolderInspectResponse>;
  createProject(input: {
    slug: string;
    name: string;
    description?: string;
    root_path?: string | null;
    code_mode?: CodeMode;
    inbound_trust_policy?: InboundTrustPolicy;
    import_v1_log?: boolean;
  }): Promise<Project>;
  importV1Log?(
    projectId: string,
    opts?: ImportV1Options,
  ): Promise<V1ImportSummary>;
  getProjectOverview(projectId: string): Promise<ProjectOverviewResponse>;
  setProjectPaused(
    projectId: string,
    paused: boolean,
    reason?: string,
  ): Promise<Project>;
  deleteProject(projectId: string): Promise<void>;
  listEvents(
    projectId: string,
    opts?: { sinceSeq?: number; limit?: number; order?: "desc" | "asc" },
  ): Promise<EventEnvelope[]>;
  searchProject(projectId: string, query: string): Promise<SearchHit[]>;

  // Milestones, Epics, Tasks
  createMilestone(
    projectId: string,
    input: {
      slug: string;
      title: string;
      description?: string;
      target_date?: string | null;
    },
  ): Promise<Milestone>;
  completeMilestone(
    projectId: string,
    milestoneId: string,
    force?: boolean,
  ): Promise<Milestone>;
  createEpic(
    projectId: string,
    input: {
      milestone_id?: string | null;
      title: string;
      outcome?: string;
      priority?: number;
    },
  ): Promise<Epic>;
  moveEpic(
    projectId: string,
    epicId: string,
    milestoneId: string | null,
  ): Promise<Epic>;
  completeEpic(
    projectId: string,
    epicId: string,
    force?: boolean,
  ): Promise<Epic>;
  createTask(
    projectId: string,
    input: {
      epic_id?: string | null;
      milestone_id?: string | null;
      title: string;
      priority?: number;
      size?: TaskSize;
      description?: string;
    },
  ): Promise<Task>;
  updateTask(
    projectId: string,
    taskId: string,
    patch: Partial<
      Pick<
        Task,
        "title" | "description" | "epic_id" | "priority" | "size" | "pct" | "status_msg"
      >
    >,
  ): Promise<Task>;
  createSubtask(
    projectId: string,
    parentTaskId: string,
    input: { title: string; size?: TaskSize; priority?: number },
  ): Promise<Task>;
  transitionTask(
    projectId: string,
    taskId: string,
    status: TaskStatus,
    note?: string,
  ): Promise<Task>;
  completeTask(
    projectId: string,
    taskId: string,
    force?: boolean,
  ): Promise<Task>;

  // Questions, Decisions & Approvals
  listDecisions(projectId: string): Promise<Decision[]>;
  createDecision(
    projectId: string,
    input: {
      title: string;
      body?: string;
      alternatives?: string[];
      status?: DecisionStatus;
      question_id?: string | null;
      task_id?: string | null;
      epic_id?: string | null;
    },
  ): Promise<Decision>;
  supersedeDecision(
    projectId: string,
    decisionId: string,
    newDecisionId: string,
  ): Promise<Decision>;

  // Artifacts (A#)
  listArtifacts(
    projectId: string,
    opts?: ListArtifactsOpts,
  ): Promise<Artifact[]>;
  getArtifact(projectId: string, artifactRef: string): Promise<ArtifactDetail>;
  createArtifact(
    projectId: string,
    input: CreateArtifactInput,
  ): Promise<Artifact>;
  updateArtifact(
    projectId: string,
    artifactRef: string,
    patch: UpdateArtifactInput,
  ): Promise<Artifact>;
  approveArtifact(
    projectId: string,
    artifactRef: string,
    input: ApproveArtifactInput,
  ): Promise<ApproveArtifactResponse>;
  deleteArtifact(projectId: string, artifactRef: string): Promise<void>;
  listQuestions(projectId: string): Promise<Question[]>;
  askQuestion(
    projectId: string,
    input: {
      title: string;
      why?: string;
      body?: string;
      task_id?: string | null;
      priority?: number;
      pick?: [string, number] | null;
    },
  ): Promise<Question>;
  listPickHistory(
    projectId: string,
    questionId: string,
  ): Promise<PickHistoryEntry[]>;
  proposePick(
    projectId: string,
    questionId: string,
    pickText: string,
    surePct: number,
    rationale?: string,
  ): Promise<Question>;
  answerQuestion(
    projectId: string,
    questionId: string,
    summary: string,
  ): Promise<Question>;
  listApprovals(
    projectId: string,
    entityKind: EntityKind,
    entityId: string,
  ): Promise<Approval[]>;
  recordApproval(
    projectId: string,
    entityKind: EntityKind,
    entityId: string,
    verdict: ApprovalVerdict,
    note?: string,
  ): Promise<Approval>;

  // Calm Inbox
  getInbox(projectId?: string): Promise<CalmInboxResponse>;
  ackInboxItem(itemId: string, serverId?: string): Promise<void>;
  ackAllInbox(projectId?: string, tier?: InboxTier): Promise<void>;

  // Rooms, Threads & Messages
  listRooms(projectId: string): Promise<Room[]>;
  createRoom(
    projectId: string,
    input: {
      slug: string;
      name: string;
      description?: string;
      coordinator_watch?: boolean;
    },
  ): Promise<Room>;
  archiveRoom(projectId: string, roomId: string): Promise<void>;
  listThreads(projectId: string, roomId?: string): Promise<Thread[]>;
  createRoomThread(
    projectId: string,
    roomId: string,
    title: string,
  ): Promise<Thread>;
  deleteThread(projectId: string, threadId: string): Promise<void>;
  ensureEntityThread(
    projectId: string,
    entityKind: EntityKind,
    entityId: string,
  ): Promise<Thread>;
  listMessages(projectId: string, threadId: string): Promise<Message[]>;
  postMessage(
    projectId: string,
    threadId: string,
    body: string,
    replyToMessageId?: string,
  ): Promise<Message>;
  listThreadSubscriptions(
    projectId: string,
    threadId: string,
  ): Promise<ThreadSubscription[]>;
  updateThreadSubscription(
    projectId: string,
    threadId: string,
    state: "subscribed" | "muted",
  ): Promise<ThreadSubscription>;
  promoteMessage(
    projectId: string,
    messageId: string,
    targetKind: EntityKind,
    title: string,
  ): Promise<{ entity_kind: EntityKind; entity_id: string }>;

  // Party, Telemetry & Coordinator
  listAgents(projectId: string): Promise<AgentRosterEntry[]>;
  joinAgent(
    projectId: string,
    input: {
      slug: string;
      display_name?: string;
      tool?: string;
      role_profile?: AgentRoleProfile;
      pool_mode?: PoolMode;
      delivery_mode?: DeliveryMode;
      max_concurrent_tasks?: number;
      min_quota_pct?: number | null;
      capabilities?: string[];
    },
  ): Promise<JoinAgentResponse>;
  leaveAgent(projectId: string, principalId: string): Promise<void>;
  listTelemetry(projectId: string): Promise<AgentTelemetry[]>;
  updateAgentPool(
    projectId: string,
    principalId: string,
    poolMode: PoolMode,
    maxConcurrentTasks?: number,
  ): Promise<void>;
  updateAgentRole(
    projectId: string,
    principalId: string,
    roleProfile: AgentRoleProfile,
  ): Promise<void>;
  reassignCoordinator(
    projectId: string,
    agentPrincipalId: string,
    handoffNote?: string,
  ): Promise<void>;
  runPatrol(projectId: string): Promise<{ skipped: boolean }>;

  // Settings / Governance: Members, Invites, Credentials, Harnesses & Analyst
  listMembers(projectId: string): Promise<ProjectMembership[]>;
  upsertMember(
    projectId: string,
    principalId: string,
    role: ProjectRole,
  ): Promise<ProjectMembership>;
  removeMember(
    projectId: string,
    principalId: string,
  ): Promise<{ removed: boolean; closed_streams: number }>;
  createInvite(input: {
    server_role?: ServerRole;
    project_id?: string;
    project_role?: ProjectRole;
    suggested_handle?: string;
  }): Promise<CreateInviteResponse>;
  listCredentials(): Promise<CredentialRecord[]>;
  listPasskeys?(): Promise<PasskeySummary[]>;
  deletePasskey?(credentialIdB64: string): Promise<void>;
  mintAgentPat(input: {
    name: string;
    project_id?: string;
    subagent_ro?: boolean;
  }): Promise<MintAgentTokenResponse>;
  revokeCredential(id: string): Promise<RevokeCredentialResponse>;
  listHarnessPresets(projectId?: string): Promise<HarnessPresetInfo[]>;
  getProjectHarness(projectId: string): Promise<ProjectHarnessResponse>;
  putProjectHarness(
    projectId: string,
    layer: PolicyLayer,
    yaml: string,
  ): Promise<PutHarnessLayerResponse>;
  joinAnalyst(
    projectId: string,
    input: { slug: string; tool?: string },
  ): Promise<JoinAgentResponse>;
  runAnalyst(
    projectId: string,
    trigger?: "manual" | "scheduled",
  ): Promise<RunAnalystResponse>;

  // Optional Insights (Phase 4c conditional tab)
  listInsights?(projectId: string): Promise<InsightReport[]>;
  promoteInsightRecommendation?(
    projectId: string,
    recId: string,
  ): Promise<PromoteInsightRecommendationResponse>;
  dismissInsightRecommendation?(
    projectId: string,
    recId: string,
  ): Promise<{ recommendation: InsightReport["recommendations"][number] }>;

  // Linked External Identities & External Sync / Quarantine
  listMyIdentities?(): Promise<ExternalIdentitiesResponse>;
  linkExternalIdentity?(input: {
    provider: "github" | "linear";
    token?: string;
    external_user_id?: string;
    external_handle?: string;
    email?: string;
  }): Promise<ExternalIdentity>;
  linkGithubViaCli?(): Promise<ExternalIdentity>;
  unlinkExternalIdentity?(id: string): Promise<{ unlinked: boolean }>;
  listSyncConnectors?(projectId: string): Promise<ProjectConnector[]>;
  createSyncConnector?(
    projectId: string,
    input: {
      provider: SyncProvider;
      name: string;
      repo?: string;
      team_key?: string;
      inbound_trust_policy?: InboundTrustPolicy;
      enabled?: boolean;
      token?: string;
    },
  ): Promise<ProjectConnector>;
  updateSyncConnectorPolicy?(
    projectId: string,
    connectorId: string,
    input: {
      inbound_trust_policy: InboundTrustPolicy;
      enabled: boolean;
    },
  ): Promise<ProjectConnector>;
  deleteSyncConnector?(
    projectId: string,
    connectorId: string,
  ): Promise<{ deleted: boolean }>;
  listSyncQuarantine?(
    projectId: string,
    status?: "pending" | "promoted" | "dismissed",
  ): Promise<QuarantineItem[]>;
  decideSyncQuarantine?(
    projectId: string,
    itemId: string,
    decision: "promoted" | "dismissed",
  ): Promise<QuarantineItem>;

  // Real-time SSE stream
  subscribeEvents(
    projectId: string | undefined,
    onEvent: (ev: StreamEvent) => void,
  ): () => void;
}

export class ApiHttpError extends Error {
  readonly status: number;
  readonly code?: string;
  constructor(status: number, message: string, code?: string) {
    super(message);
    this.name = "ApiHttpError";
    this.status = status;
    this.code = code;
  }
}

/**
 * Normalize either live `GET /v1/projects/{id}/insights` (`{ count, reports: PerformanceReport[] }`)
 * or pre-formatted `InsightReport[]` into the UI's `InsightReport[]` shape.
 */
export function normalizeInsightReports(raw: unknown): InsightReport[] {
  const list: unknown[] = Array.isArray(raw)
    ? raw
    : raw &&
        typeof raw === "object" &&
        Array.isArray((raw as { reports?: unknown[] }).reports)
      ? (raw as { reports: unknown[] }).reports
      : [];

  return list.map((entry, idx) => {
    const r = (entry ?? {}) as Record<string, unknown>;
    if (Array.isArray(r.metrics) && typeof r.title === "string") {
      return r as unknown as InsightReport;
    }
    const triggerKind =
      typeof r.trigger_kind === "string" ? r.trigger_kind : "manual";
    const summaryMd =
      typeof r.summary_md === "string"
        ? r.summary_md
        : typeof r.summary === "string"
          ? r.summary
          : "";
    const firstLine =
      summaryMd
        .split("\n")
        .map((s) => s.replace(/^#+\s*/, "").trim())
        .find((s) => s.length > 0) ||
      `Performance Review (${triggerKind})`;

    const snap = (r.metrics ?? {}) as Record<string, Record<string, unknown>>;
    const metrics: InsightReport["metrics"] = [];
    const hs = snap.human_starvation;
    if (hs) {
      const openQ = Number(hs.open_blocking_questions ?? 0);
      metrics.push({
        label: "Open Blocking Q#",
        value: String(openQ),
        tone: openQ > 0 ? "warn" : "ok",
      });
    }
    const bp = snap.blocked_priority;
    if (bp) {
      const p01 =
        Number(bp.blocked_p0_count ?? 0) + Number(bp.blocked_p1_count ?? 0);
      metrics.push({
        label: "Blocked P0/P1",
        value: String(p01),
        tone: p01 > 0 ? "bad" : "ok",
      });
    }
    const hr = snap.harness_rejections;
    if (hr) {
      const fpr = hr.first_pass_rate_pct;
      metrics.push({
        label: "First-Pass Approval",
        value: typeof fpr === "number" ? `${fpr}%` : "n/a",
        tone:
          typeof fpr === "number"
            ? fpr >= 80
              ? "ok"
              : fpr >= 50
                ? "warn"
                : "bad"
            : "ok",
      });
    }
    const sc = snap.scope_creep;
    if (sc) {
      const creep = Number(sc.scope_creep_pct ?? 0);
      metrics.push({
        label: "Scope Creep",
        value: `${creep >= 0 ? "+" : ""}${creep}%`,
        tone: creep > 25 ? "warn" : "ok",
      });
    }
    const sp = snap.subtraction_pruning;
    if (sp) {
      const pruneCandidates = Array.isArray(sp.prune_candidates)
        ? sp.prune_candidates.length
        : 0;
      metrics.push({
        label: "Prune Candidates",
        value: String(pruneCandidates),
        tone: pruneCandidates > 0 ? "warn" : "ok",
      });
      const netSubtracted = Number(sp.net_subtracted_tasks ?? 0);
      const highBloatCount = Array.isArray(sp.high_bloat_areas)
        ? sp.high_bloat_areas.length
        : 0;
      if (netSubtracted > 0 || highBloatCount > 0) {
        metrics.push({
          label: "Net Subtracted",
          value: String(netSubtracted),
          tone: netSubtracted > 0 ? "ok" : "warn",
        });
      }
    }

    const recsRaw = Array.isArray(r.recommendations) ? r.recommendations : [];
    const recommendations: InsightReport["recommendations"] = recsRaw.map(
      (rec, ri) => {
        const recObj = (rec ?? {}) as Record<string, unknown>;
        const kindRaw = String(recObj.kind ?? "task");
        const kind =
          kindRaw === "decision" ||
          kindRaw === "harness_tweak" ||
          kindRaw === "prune"
            ? kindRaw
            : "task";
        const statusRaw =
          typeof recObj.status === "string" ? recObj.status : undefined;
        const status: "open" | "promoted" | "dismissed" =
          statusRaw === "promoted" ||
          statusRaw === "dismissed" ||
          statusRaw === "open"
            ? statusRaw
            : recObj.promoted === true
              ? "promoted"
              : "open";
        const targetEntityId =
          typeof recObj.target_entity_id === "string"
            ? recObj.target_entity_id
            : null;
        const promotedEntityKind =
          typeof recObj.promoted_entity_kind === "string"
            ? recObj.promoted_entity_kind
            : null;
        const promotedEntityId =
          typeof recObj.promoted_entity_id === "string"
            ? recObj.promoted_entity_id
            : null;
        return {
          id: String(recObj.id ?? `rec_${ri}`),
          kind,
          title: String(recObj.title ?? "Recommendation"),
          rationale: String(recObj.rationale ?? ""),
          severity:
            typeof recObj.severity === "string" ? recObj.severity : undefined,
          status,
          target_entity_id: targetEntityId,
          promoted_entity_kind: promotedEntityKind,
          promoted_entity_id: promotedEntityId,
          promoted: status === "promoted",
        };
      },
    );

    return {
      id: String(r.id ?? `report_${idx}`),
      title: firstLine,
      summary: summaryMd,
      created_at_ms: Number(r.created_at_ms ?? Date.now()),
      metrics,
      recommendations,
    };
  });
}
