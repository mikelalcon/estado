import type {
  AgentRosterEntry,
  AgentTelemetry,
  Approval,
  ApprovalVerdict,
  AuthMeResponse,
  AuthProvidersResponse,
  CalmInboxResponse,
  CreatePairResponse,
  EntityKind,
  Epic,
  InboxItem,
  InboxTier,
  InsightReport,
  InvitePreviewResponse,
  Message,
  Milestone,
  PickHistoryEntry,
  PoolMode,
  Project,
  ProjectOverviewResponse,
  Question,
  Room,
  SearchHit,
  Task,
  TaskSize,
  TaskStatus,
  Thread,
  ThreadSubscription,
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
}

export type ConnectionState = "connected" | "reconnecting" | "offline" | "demo";

export interface StreamEvent {
  type: "inbox_item" | "revoked" | "connected" | "reconnecting";
  item?: InboxItem;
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
  }): Promise<ServerProfile>;
  removeServer?(serverId: string): void;
  getAggregatedInbox?(): Promise<CalmInboxResponse>;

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

  // Projects & Overview
  listProjects(): Promise<Project[]>;
  getProjectOverview(projectId: string): Promise<ProjectOverviewResponse>;
  setProjectPaused(
    projectId: string,
    paused: boolean,
    reason?: string,
  ): Promise<Project>;
  searchProject(projectId: string, query: string): Promise<SearchHit[]>;

  // Milestones, Epics, Tasks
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
      Pick<Task, "title" | "description" | "epic_id" | "priority" | "size" | "pct">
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

  // Questions & Approvals
  listQuestions(projectId: string): Promise<Question[]>;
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
  listThreads(projectId: string, roomId?: string): Promise<Thread[]>;
  createRoomThread(
    projectId: string,
    roomId: string,
    title: string,
  ): Promise<Thread>;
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
  listTelemetry(projectId: string): Promise<AgentTelemetry[]>;
  updateAgentPool(
    projectId: string,
    principalId: string,
    poolMode: PoolMode,
    maxConcurrentTasks?: number,
  ): Promise<void>;
  reassignCoordinator(
    projectId: string,
    agentPrincipalId: string,
    handoffNote?: string,
  ): Promise<void>;
  runPatrol(projectId: string): Promise<{ skipped: boolean }>;

  // Optional Insights (Phase 4c conditional tab)
  listInsights?(projectId: string): Promise<InsightReport[]>;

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
