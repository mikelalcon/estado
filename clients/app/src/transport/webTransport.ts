// Single-Server Web PWA Transport (Phase 3 / 78.3)
// - Same-origin fetch with `credentials: "include"` and `X-Estado-CSRF: 1` on mutations
// - Live EventSource("/v1/events/stream") with exponential backoff reconnect
// - SnapshotCache read-cache + FIFO idempotent OfflineOutbox flushing on reconnect
// - Strictly ZERO `@tauri-apps/*` references!

import { normalizeHarnessPresets } from "../lib/harnessBuilder";
import {
  OfflineOutbox,
  SnapshotCache,
  type OutboxMutation,
} from "../lib/offlineOutbox";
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
import {
  ApiHttpError,
  normalizeInsightReports,
  type ClientCapabilities,
  type ConnectionState,
  type EstadoTransport,
  type StreamEvent,
} from "./types";

const SERVER_ID = "same-origin";

export class WebTransport implements EstadoTransport {
  readonly capabilities: ClientCapabilities = {
    multiServer: false,
    canConnectRemoteServer: false,
    canGeneratePairCode: true,
    nativeVoice: false,
    pushNotifications: false,
    offlineQueue: true,
    authMethods: [
      "local_auto",
      "oauth_github",
      "oauth_google",
      "passkey",
      "invite",
    ],
  };

  private outbox = new OfflineOutbox();
  private cache = new SnapshotCache();
  private connectionState: ConnectionState =
    typeof navigator !== "undefined" && !navigator.onLine
      ? "offline"
      : "connected";
  private statusListeners = new Set<() => void>();

  constructor() {
    this.outbox.subscribe(() => this.emitStatus());
    if (typeof window !== "undefined") {
      window.addEventListener("online", () => {
        this.setConnectionState("connected");
        void this.flushOutbox();
      });
      window.addEventListener("offline", () => {
        this.setConnectionState("offline");
      });
    }
  }

  private setConnectionState(next: ConnectionState): void {
    if (this.connectionState !== next) {
      this.connectionState = next;
      this.emitStatus();
    }
  }

  private emitStatus(): void {
    for (const fn of this.statusListeners) fn();
  }

  getConnectionState(): ConnectionState {
    return this.connectionState;
  }

  getPendingOutboxCount(): number {
    return this.outbox.pendingCount(SERVER_ID);
  }

  subscribeStatus(listener: () => void): () => void {
    this.statusListeners.add(listener);
    return () => this.statusListeners.delete(listener);
  }

  async flushOutbox(): Promise<number> {
    const report = await this.outbox.flush(async (mut: OutboxMutation) => {
      try {
        const res = await fetch(mut.path, {
          method: mut.method,
          credentials: "include",
          headers: {
            "Content-Type": "application/json",
            "X-Estado-CSRF": "1",
            "X-Idempotency-Key": mut.idempotencyKey,
          },
          body: mut.body !== undefined ? JSON.stringify(mut.body) : undefined,
        });
        if (res.ok) return { ok: true };
        const retryable = res.status >= 500 || res.status === 429;
        return {
          ok: false,
          retryable,
          status: res.status,
          error: `HTTP ${res.status}`,
        };
      } catch (err) {
        return {
          ok: false,
          retryable: true,
          error: err instanceof Error ? err.message : "Network error",
        };
      }
    }, SERVER_ID);
    return report.flushed;
  }

  private async request<T>(
    method: "GET" | "POST" | "PUT" | "PATCH" | "DELETE",
    path: string,
    body?: unknown,
    opts?: { cacheKey?: string; idempotencyKey?: string; queueOffline?: boolean },
  ): Promise<T> {
    const headers: Record<string, string> = {};
    if (method !== "GET") {
      headers["X-Estado-CSRF"] = "1";
    }
    if (body !== undefined) {
      headers["Content-Type"] = "application/json";
    }
    if (opts?.idempotencyKey) {
      headers["X-Idempotency-Key"] = opts.idempotencyKey;
    }

    try {
      const res = await fetch(path, {
        method,
        credentials: "include",
        headers,
        body: body !== undefined ? JSON.stringify(body) : undefined,
      });

      this.setConnectionState("connected");

      if (!res.ok) {
        let msg = `Request failed (${res.status})`;
        let code: string | undefined;
        try {
          const errJson = (await res.json()) as {
            error?: string | { code?: string; message?: string };
            message?: string;
            code?: string;
          };
          if (typeof errJson.error === "string") {
            msg = errJson.error;
          } else if (errJson.error && typeof errJson.error === "object") {
            msg = errJson.error.message || msg;
            code = errJson.error.code || code;
          } else if (errJson.message) {
            msg = errJson.message;
          }
          code = code || errJson.code;
        } catch {
          // Non-JSON error body
        }
        throw new ApiHttpError(res.status, msg, code);
      }

      if (res.status === 204) {
        return undefined as T;
      }

      const data = (await res.json()) as T;
      if (method === "GET" && opts?.cacheKey) {
        this.cache.set(SERVER_ID, opts.cacheKey, data);
      }
      return data;
    } catch (err) {
      if (err instanceof ApiHttpError) {
        throw err;
      }
      // Network failure / offline fallback
      this.setConnectionState("offline");

      if (method === "GET" && opts?.cacheKey) {
        const cached = this.cache.get<T>(SERVER_ID, opts.cacheKey);
        if (cached) return cached.value;
      }

      if (method !== "GET" && opts?.queueOffline) {
        this.outbox.enqueue({
          serverId: SERVER_ID,
          idempotencyKey:
            opts.idempotencyKey ?? `${method}:${path}:${Date.now()}`,
          method,
          path,
          body,
        });
        return undefined as T;
      }

      throw err;
    }
  }

  // --- Auth & Onboarding ---

  getAuthProviders(): Promise<AuthProvidersResponse> {
    return this.request("GET", "/v1/auth/providers");
  }

  async getAuthMe(): Promise<AuthMeResponse | null> {
    try {
      return await this.request<AuthMeResponse>("GET", "/v1/auth/me", undefined, {
        cacheKey: "auth_me",
      });
    } catch (err) {
      if (err instanceof ApiHttpError && err.status === 401) {
        return null;
      }
      throw err;
    }
  }

  async localBootstrap(input?: {
    handle?: string;
    display_name?: string;
    secret?: string;
  }): Promise<AuthMeResponse> {
    await this.request("POST", "/v1/auth/local-bootstrap", input ?? {});
    const me = await this.getAuthMe();
    if (!me) throw new ApiHttpError(401, "Bootstrap succeeded but session cookie was not persisted");
    return me;
  }

  async logout(): Promise<void> {
    await this.request("POST", "/v1/auth/logout");
  }

  createPairingCode(deviceName?: string): Promise<CreatePairResponse> {
    return this.request("POST", "/v1/auth/pair", {
      device_name: deviceName || "Estado Mobile",
    });
  }

  previewInvite(token: string): Promise<InvitePreviewResponse> {
    return this.request(
      "GET",
      `/v1/auth/invites/preview?token=${encodeURIComponent(token)}`,
    );
  }

  async acceptInvite(input: {
    token: string;
    handle?: string;
    display_name?: string;
  }): Promise<AuthMeResponse> {
    await this.request("POST", "/v1/auth/invites/accept", input);
    const me = await this.getAuthMe();
    if (!me) throw new ApiHttpError(401, "Invite accepted but session unavailable");
    return me;
  }

  getOAuthStartUrl(provider: "github" | "google", redirectTo = "/"): string {
    return `/v1/auth/oauth/${provider}/start?redirect_to=${encodeURIComponent(redirectTo)}`;
  }

  async loginWithPasskey(handle?: string): Promise<AuthMeResponse> {
    if (
      typeof navigator === "undefined" ||
      !("credentials" in navigator) ||
      typeof PublicKeyCredential === "undefined"
    ) {
      throw new Error("Passkeys (WebAuthn) are not supported in this browser");
    }
    const start = await this.request<{
      challenge_id: string;
      challenge_b64: string;
      rp_id?: string;
      allow_credentials?: Array<{ id_b64: string }>;
    }>("POST", "/v1/auth/passkey/login/start", { handle });

    const fromB64Url = (b64: string): Uint8Array<ArrayBuffer> => {
      const norm = b64.replace(/-/g, "+").replace(/_/g, "/");
      const pad = norm.length % 4 === 0 ? "" : "=".repeat(4 - (norm.length % 4));
      const bin = atob(norm + pad);
      const buf = new ArrayBuffer(bin.length);
      const out = new Uint8Array(buf);
      for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
      return out;
    };
    const toB64Url = (buf: ArrayBuffer): string => {
      const bytes = new Uint8Array(buf);
      let str = "";
      for (let i = 0; i < bytes.length; i++) str += String.fromCharCode(bytes[i]);
      return btoa(str).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/g, "");
    };

    const assertion = (await navigator.credentials.get({
      publicKey: {
        challenge: fromB64Url(start.challenge_b64),
        rpId: start.rp_id,
        userVerification: "preferred",
        allowCredentials: start.allow_credentials?.map((c) => ({
          type: "public-key",
          id: fromB64Url(c.id_b64),
        })),
      },
    })) as PublicKeyCredential | null;

    if (!assertion) throw new Error("Passkey sign-in cancelled");
    const resp = assertion.response as AuthenticatorAssertionResponse;

    await this.request("POST", "/v1/auth/passkey/login/finish", {
      challenge_id: start.challenge_id,
      credential_id_b64: toB64Url(assertion.rawId),
      authenticator_data_b64: toB64Url(resp.authenticatorData),
      client_data_json_b64: toB64Url(resp.clientDataJSON),
      signature_b64: toB64Url(resp.signature),
    });

    const me = await this.getAuthMe();
    if (!me) throw new ApiHttpError(401, "Passkey verified but session unavailable");
    return me;
  }

  getDeviceCodeInfo(userCode: string): Promise<DeviceCodeInfo> {
    return this.request(
      "GET",
      `/v1/auth/device/info?user_code=${encodeURIComponent(userCode)}`,
    );
  }

  approveDeviceCode(input: {
    user_code: string;
    approve: boolean;
    policy?: SpawnerPolicy;
  }): Promise<{ status: string; user_code: string }> {
    return this.request("POST", "/v1/auth/device/approve", input);
  }

  // --- Projects & Overview ---

  listProjects(): Promise<Project[]> {
    return this.request("GET", "/v1/projects", undefined, {
      cacheKey: "projects",
    });
  }

  inspectFolder(path: string): Promise<FolderInspectResponse> {
    return this.request("POST", "/v1/projects/inspect-folder", { path });
  }

  createProject(input: {
    slug: string;
    name: string;
    description?: string;
    root_path?: string | null;
    code_mode?: CodeMode;
    inbound_trust_policy?: InboundTrustPolicy;
    import_v1_log?: boolean;
  }): Promise<Project> {
    return this.request("POST", "/v1/projects", input);
  }

  importV1Log(
    projectId: string,
    opts?: ImportV1Options,
  ): Promise<V1ImportSummary> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/import-v1`,
      opts ?? {},
    );
  }

  getProjectOverview(projectId: string): Promise<ProjectOverviewResponse> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/overview`,
      undefined,
      { cacheKey: `overview:${projectId}` },
    );
  }

  setProjectPaused(
    projectId: string,
    paused: boolean,
    reason?: string,
  ): Promise<Project> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/pause`,
      { paused, reason },
    );
  }

  async deleteProject(projectId: string): Promise<void> {
    await this.request(
      "DELETE",
      `/v1/projects/${encodeURIComponent(projectId)}`,
    );
  }

  listEvents(
    projectId: string,
    opts?: { sinceSeq?: number; limit?: number; order?: "desc" | "asc" },
  ): Promise<EventEnvelope[]> {
    const qs = new URLSearchParams();
    if (opts?.sinceSeq !== undefined && opts.sinceSeq > 0) {
      qs.set("since_seq", String(opts.sinceSeq));
    }
    if (opts?.limit !== undefined) {
      qs.set("limit", String(opts.limit));
    }
    if (opts?.order) {
      qs.set("order", opts.order);
    }
    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/events${suffix}`,
    );
  }

  searchProject(projectId: string, query: string): Promise<SearchHit[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/search?q=${encodeURIComponent(query)}`,
    );
  }

  // --- Milestones, Epics, Tasks ---

  createMilestone(
    projectId: string,
    input: {
      slug: string;
      title: string;
      description?: string;
      target_date?: string | null;
    },
  ): Promise<Milestone> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/milestones`,
      input,
    );
  }

  completeMilestone(
    projectId: string,
    milestoneId: string,
    force = false,
  ): Promise<Milestone> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/milestones/${encodeURIComponent(milestoneId)}/complete`,
      { force },
    );
  }

  createEpic(
    projectId: string,
    input: {
      milestone_id?: string | null;
      title: string;
      outcome?: string;
      priority?: number;
    },
  ): Promise<Epic> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/epics`,
      input,
    );
  }

  moveEpic(
    projectId: string,
    epicId: string,
    milestoneId: string | null,
  ): Promise<Epic> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/epics/${encodeURIComponent(epicId)}/move`,
      { milestone_id: milestoneId },
    );
  }

  completeEpic(
    projectId: string,
    epicId: string,
    force = false,
  ): Promise<Epic> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/epics/${encodeURIComponent(epicId)}/complete`,
      { force },
    );
  }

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
  ): Promise<Task> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/tasks`,
      input,
    );
  }

  updateTask(
    projectId: string,
    taskId: string,
    patch: Partial<
      Pick<
        Task,
        "title" | "description" | "epic_id" | "priority" | "size" | "pct" | "status_msg"
      >
    >,
  ): Promise<Task> {
    return this.request(
      "PATCH",
      `/v1/projects/${encodeURIComponent(projectId)}/tasks/${encodeURIComponent(taskId)}`,
      patch,
    );
  }

  createSubtask(
    projectId: string,
    parentTaskId: string,
    input: { title: string; size?: TaskSize; priority?: number },
  ): Promise<Task> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/tasks/${encodeURIComponent(parentTaskId)}/subtasks`,
      input,
    );
  }

  transitionTask(
    projectId: string,
    taskId: string,
    status: TaskStatus,
    note?: string,
  ): Promise<Task> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/tasks/${encodeURIComponent(taskId)}/transition`,
      { status, note },
    );
  }

  completeTask(
    projectId: string,
    taskId: string,
    force = false,
  ): Promise<Task> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/tasks/${encodeURIComponent(taskId)}/complete`,
      { force },
    );
  }

  // --- Questions & Approvals ---

  listDecisions(projectId: string): Promise<Decision[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/decisions`,
      undefined,
      { cacheKey: `decisions:${projectId}` },
    );
  }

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
  ): Promise<Decision> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/decisions`,
      input,
    );
  }

  supersedeDecision(
    projectId: string,
    decisionId: string,
    newDecisionId: string,
  ): Promise<Decision> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/decisions/${encodeURIComponent(decisionId)}/supersede`,
      { new_decision_id: newDecisionId },
    );
  }

  // --- Artifacts (A#) ---

  listArtifacts(
    projectId: string,
    opts?: ListArtifactsOpts,
  ): Promise<Artifact[]> {
    const qs = new URLSearchParams();
    if (opts?.kind) qs.set("kind", opts.kind);
    if (opts?.status) qs.set("status", opts.status);
    if (opts?.entity_kind) qs.set("entity_kind", opts.entity_kind);
    if (opts?.entity_id) qs.set("entity_id", opts.entity_id);
    if (opts?.task) qs.set("task", opts.task);
    if (opts?.include_deleted) qs.set("include_deleted", "true");
    const suffix = qs.toString() ? `?${qs.toString()}` : "";
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/artifacts${suffix}`,
      undefined,
      { cacheKey: `artifacts:${projectId}${suffix}` },
    );
  }

  getArtifact(projectId: string, artifactRef: string): Promise<ArtifactDetail> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/artifacts/${encodeURIComponent(artifactRef)}`,
      undefined,
      { cacheKey: `artifact:${projectId}:${artifactRef}` },
    );
  }

  createArtifact(
    projectId: string,
    input: CreateArtifactInput,
  ): Promise<Artifact> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/artifacts`,
      input,
    );
  }

  updateArtifact(
    projectId: string,
    artifactRef: string,
    patch: UpdateArtifactInput,
  ): Promise<Artifact> {
    return this.request(
      "PATCH",
      `/v1/projects/${encodeURIComponent(projectId)}/artifacts/${encodeURIComponent(artifactRef)}`,
      patch,
    );
  }

  approveArtifact(
    projectId: string,
    artifactRef: string,
    input: ApproveArtifactInput,
  ): Promise<ApproveArtifactResponse> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/artifacts/${encodeURIComponent(artifactRef)}/approve`,
      input,
    );
  }

  async deleteArtifact(projectId: string, artifactRef: string): Promise<void> {
    await this.request(
      "DELETE",
      `/v1/projects/${encodeURIComponent(projectId)}/artifacts/${encodeURIComponent(artifactRef)}`,
    );
  }

  listQuestions(projectId: string): Promise<Question[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/questions`,
      undefined,
      { cacheKey: `questions:${projectId}` },
    );
  }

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
  ): Promise<Question> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/questions`,
      input,
    );
  }

  listPickHistory(
    projectId: string,
    questionId: string,
  ): Promise<PickHistoryEntry[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/questions/${encodeURIComponent(questionId)}/picks`,
    );
  }

  async proposePick(
    projectId: string,
    questionId: string,
    pickText: string,
    surePct: number,
    rationale?: string,
  ): Promise<Question> {
    const res = await this.request<{ question: Question }>(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/questions/${encodeURIComponent(questionId)}/pick`,
      { pick_text: pickText, sure_pct: surePct, rationale },
    );
    return res.question;
  }

  answerQuestion(
    projectId: string,
    questionId: string,
    summary: string,
  ): Promise<Question> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/questions/${encodeURIComponent(questionId)}/answer`,
      { summary },
      {
        queueOffline: true,
        idempotencyKey: `answer:${projectId}:${questionId}:${summary.slice(0, 32)}`,
      },
    );
  }

  listApprovals(
    projectId: string,
    entityKind: EntityKind,
    entityId: string,
  ): Promise<Approval[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/entities/${encodeURIComponent(entityKind)}/${encodeURIComponent(entityId)}/approvals`,
    );
  }

  recordApproval(
    projectId: string,
    entityKind: EntityKind,
    entityId: string,
    verdict: ApprovalVerdict,
    note?: string,
  ): Promise<Approval> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/entities/${encodeURIComponent(entityKind)}/${encodeURIComponent(entityId)}/approvals`,
      { verdict, note },
      {
        queueOffline: true,
        idempotencyKey: `approval:${projectId}:${entityKind}:${entityId}:${verdict}`,
      },
    );
  }

  // --- Calm Inbox ---

  getInbox(projectId?: string): Promise<CalmInboxResponse> {
    const qs = projectId ? `?project_id=${encodeURIComponent(projectId)}` : "";
    return this.request("GET", `/v1/inbox${qs}`, undefined, {
      cacheKey: `inbox:${projectId ?? "all"}`,
    });
  }

  async ackInboxItem(itemId: string): Promise<void> {
    await this.request(
      "POST",
      `/v1/inbox/${encodeURIComponent(itemId)}/ack`,
      undefined,
      {
        queueOffline: true,
        idempotencyKey: `ack:${itemId}`,
      },
    );
  }

  async ackAllInbox(projectId?: string, tier?: InboxTier): Promise<void> {
    await this.request(
      "POST",
      "/v1/inbox/ack-all",
      { project_id: projectId, tier },
      {
        queueOffline: true,
        idempotencyKey: `ack-all:${projectId ?? "all"}:${tier ?? "all"}`,
      },
    );
  }

  // --- Rooms, Threads & Messages ---

  listRooms(projectId: string): Promise<Room[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/rooms`,
      undefined,
      { cacheKey: `rooms:${projectId}` },
    );
  }

  createRoom(
    projectId: string,
    input: {
      slug: string;
      name: string;
      description?: string;
      coordinator_watch?: boolean;
    },
  ): Promise<Room> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/rooms`,
      input,
    );
  }

  async archiveRoom(projectId: string, roomId: string): Promise<void> {
    await this.request(
      "DELETE",
      `/v1/projects/${encodeURIComponent(projectId)}/rooms/${encodeURIComponent(roomId)}`,
    );
  }

  async deleteThread(projectId: string, threadId: string): Promise<void> {
    await this.request(
      "DELETE",
      `/v1/projects/${encodeURIComponent(projectId)}/threads/${encodeURIComponent(threadId)}`,
    );
  }

  listThreads(projectId: string, roomId?: string): Promise<Thread[]> {
    const qs = roomId ? `?room_id=${encodeURIComponent(roomId)}` : "";
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/threads${qs}`,
      undefined,
      { cacheKey: `threads:${projectId}:${roomId ?? "all"}` },
    );
  }

  createRoomThread(
    projectId: string,
    roomId: string,
    title: string,
  ): Promise<Thread> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/rooms/${encodeURIComponent(roomId)}/threads`,
      { title },
    );
  }

  ensureEntityThread(
    projectId: string,
    entityKind: EntityKind,
    entityId: string,
  ): Promise<Thread> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/entities/${encodeURIComponent(entityKind)}/${encodeURIComponent(entityId)}/thread`,
    );
  }

  listMessages(projectId: string, threadId: string): Promise<Message[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/threads/${encodeURIComponent(threadId)}/messages`,
      undefined,
      { cacheKey: `messages:${threadId}` },
    );
  }

  postMessage(
    projectId: string,
    threadId: string,
    body: string,
    replyToMessageId?: string,
  ): Promise<Message> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/threads/${encodeURIComponent(threadId)}/messages`,
      { body, reply_to_message_id: replyToMessageId },
      {
        queueOffline: true,
        idempotencyKey: `msg:${threadId}:${Date.now()}:${body.slice(0, 24)}`,
      },
    );
  }

  listThreadSubscriptions(
    projectId: string,
    threadId: string,
  ): Promise<ThreadSubscription[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/threads/${encodeURIComponent(threadId)}/subscriptions`,
    );
  }

  updateThreadSubscription(
    projectId: string,
    threadId: string,
    state: "subscribed" | "muted",
  ): Promise<ThreadSubscription> {
    return this.request(
      "PUT",
      `/v1/projects/${encodeURIComponent(projectId)}/threads/${encodeURIComponent(threadId)}/subscription`,
      { state },
    );
  }

  promoteMessage(
    projectId: string,
    messageId: string,
    targetKind: EntityKind,
    title: string,
  ): Promise<{ entity_kind: EntityKind; entity_id: string }> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/messages/${encodeURIComponent(messageId)}/promote`,
      { target_kind: targetKind, title },
    );
  }

  // --- Party, Telemetry & Coordinator ---

  listAgents(projectId: string): Promise<AgentRosterEntry[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/agents`,
      undefined,
      { cacheKey: `agents:${projectId}` },
    );
  }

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
  ): Promise<JoinAgentResponse> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/agents/join`,
      input,
    );
  }

  async leaveAgent(projectId: string, principalId: string): Promise<void> {
    await this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/agents/${encodeURIComponent(principalId)}/leave`,
    );
  }

  listTelemetry(projectId: string): Promise<AgentTelemetry[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/telemetry`,
    );
  }

  async updateAgentPool(
    projectId: string,
    principalId: string,
    poolMode: PoolMode,
    maxConcurrentTasks?: number,
  ): Promise<void> {
    await this.request(
      "PATCH",
      `/v1/projects/${encodeURIComponent(projectId)}/agents/${encodeURIComponent(principalId)}/pool`,
      {
        pool_mode: poolMode,
        max_concurrent_tasks: maxConcurrentTasks,
      },
    );
  }

  async updateAgentRole(
    projectId: string,
    principalId: string,
    roleProfile: AgentRoleProfile,
  ): Promise<void> {
    await this.request(
      "PATCH",
      `/v1/projects/${encodeURIComponent(projectId)}/agents/${encodeURIComponent(principalId)}/role`,
      {
        role_profile: roleProfile,
      },
    );
  }

  async reassignCoordinator(
    projectId: string,
    agentPrincipalId: string,
    handoffNote?: string,
  ): Promise<void> {
    await this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/coordinator`,
      {
        agent_principal_id: agentPrincipalId,
        handoff_note: handoffNote,
      },
    );
  }

  runPatrol(projectId: string): Promise<{ skipped: boolean }> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/patrol/run`,
      {},
    );
  }

  // --- Settings / Governance: Members, Invites, Credentials, Harnesses & Analyst ---

  listMembers(projectId: string): Promise<ProjectMembership[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/members`,
    );
  }

  upsertMember(
    projectId: string,
    principalId: string,
    role: ProjectRole,
  ): Promise<ProjectMembership> {
    return this.request(
      "PUT",
      `/v1/projects/${encodeURIComponent(projectId)}/members/${encodeURIComponent(principalId)}`,
      { role },
    );
  }

  removeMember(
    projectId: string,
    principalId: string,
  ): Promise<{ removed: boolean; closed_streams: number }> {
    return this.request(
      "DELETE",
      `/v1/projects/${encodeURIComponent(projectId)}/members/${encodeURIComponent(principalId)}`,
    );
  }

  createInvite(input: {
    server_role?: ServerRole;
    project_id?: string;
    project_role?: ProjectRole;
    suggested_handle?: string;
  }): Promise<CreateInviteResponse> {
    return this.request("POST", "/v1/auth/invites", input);
  }

  listCredentials(): Promise<CredentialRecord[]> {
    return this.request("GET", "/v1/credentials");
  }

  listPasskeys(): Promise<PasskeySummary[]> {
    return this.request("GET", "/v1/auth/passkeys");
  }

  async deletePasskey(credentialIdB64: string): Promise<void> {
    await this.request(
      "DELETE",
      `/v1/auth/passkeys/${encodeURIComponent(credentialIdB64)}`,
    );
  }

  mintAgentPat(input: {
    name: string;
    project_id?: string;
    subagent_ro?: boolean;
  }): Promise<MintAgentTokenResponse> {
    return this.request("POST", "/v1/credentials/agent-token", input);
  }

  revokeCredential(id: string): Promise<RevokeCredentialResponse> {
    return this.request(
      "DELETE",
      `/v1/credentials/${encodeURIComponent(id)}`,
    );
  }

  async listHarnessPresets(projectId?: string): Promise<HarnessPresetInfo[]> {
    const qs = projectId
      ? `?project_id=${encodeURIComponent(projectId)}`
      : "";
    const raw = await this.request<unknown>("GET", `/v1/harness/presets${qs}`);
    return normalizeHarnessPresets(raw);
  }

  getProjectHarness(projectId: string): Promise<ProjectHarnessResponse> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/harness`,
    );
  }

  putProjectHarness(
    projectId: string,
    layer: PolicyLayer,
    yaml: string,
  ): Promise<PutHarnessLayerResponse> {
    return this.request(
      "PUT",
      `/v1/projects/${encodeURIComponent(projectId)}/harness/${encodeURIComponent(layer)}`,
      { yaml },
    );
  }

  joinAnalyst(
    projectId: string,
    input: { slug: string; tool?: string },
  ): Promise<JoinAgentResponse> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/analyst/join`,
      input,
    );
  }

  runAnalyst(
    projectId: string,
    trigger: "manual" | "scheduled" = "manual",
  ): Promise<RunAnalystResponse> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/analyst/run`,
      { trigger },
    );
  }

  async listInsights(projectId: string): Promise<InsightReport[]> {
    try {
      const raw = await this.request<unknown>(
        "GET",
        `/v1/projects/${encodeURIComponent(projectId)}/insights`,
      );
      return normalizeInsightReports(raw);
    } catch {
      return [];
    }
  }

  promoteInsightRecommendation(
    projectId: string,
    recId: string,
  ): Promise<PromoteInsightRecommendationResponse> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/insights/recommendations/${encodeURIComponent(recId)}/promote`,
      {},
    );
  }

  dismissInsightRecommendation(
    projectId: string,
    recId: string,
  ): Promise<{ recommendation: InsightReport["recommendations"][number] }> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/insights/recommendations/${encodeURIComponent(recId)}/dismiss`,
      {},
    );
  }

  // --- Linked External Identities & External Sync / Quarantine ---

  listMyIdentities(): Promise<ExternalIdentitiesResponse> {
    return this.request("GET", "/v1/auth/me/identities");
  }

  linkExternalIdentity(input: {
    provider: "github" | "linear";
    token?: string;
    external_user_id?: string;
    external_handle?: string;
    email?: string;
  }): Promise<ExternalIdentity> {
    return this.request("POST", "/v1/auth/me/identities/link", input);
  }

  linkGithubViaCli(): Promise<ExternalIdentity> {
    return this.request("POST", "/v1/auth/me/identities/link-gh-cli", {});
  }

  unlinkExternalIdentity(id: string): Promise<{ unlinked: boolean }> {
    return this.request(
      "DELETE",
      `/v1/auth/me/identities/${encodeURIComponent(id)}`,
    );
  }

  listSyncConnectors(projectId: string): Promise<ProjectConnector[]> {
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/sync/connectors`,
    );
  }

  createSyncConnector(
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
  ): Promise<ProjectConnector> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/sync/connectors`,
      input,
    );
  }

  updateSyncConnectorPolicy(
    projectId: string,
    connectorId: string,
    input: {
      inbound_trust_policy: InboundTrustPolicy;
      enabled: boolean;
    },
  ): Promise<ProjectConnector> {
    return this.request(
      "PATCH",
      `/v1/projects/${encodeURIComponent(projectId)}/sync/connectors/${encodeURIComponent(connectorId)}`,
      input,
    );
  }

  deleteSyncConnector(
    projectId: string,
    connectorId: string,
  ): Promise<{ deleted: boolean }> {
    return this.request(
      "DELETE",
      `/v1/projects/${encodeURIComponent(projectId)}/sync/connectors/${encodeURIComponent(connectorId)}`,
    );
  }

  listSyncQuarantine(
    projectId: string,
    status?: "pending" | "promoted" | "dismissed",
  ): Promise<QuarantineItem[]> {
    const qs = status ? `?status=${encodeURIComponent(status)}` : "";
    return this.request(
      "GET",
      `/v1/projects/${encodeURIComponent(projectId)}/sync/quarantine${qs}`,
    );
  }

  decideSyncQuarantine(
    projectId: string,
    itemId: string,
    decision: "promoted" | "dismissed",
  ): Promise<QuarantineItem> {
    return this.request(
      "POST",
      `/v1/projects/${encodeURIComponent(projectId)}/sync/quarantine/${encodeURIComponent(itemId)}/decide`,
      { decision },
    );
  }

  // --- Live SSE stream with exponential backoff reconnect ---

  subscribeEvents(
    projectId: string | undefined,
    onEvent: (ev: StreamEvent) => void,
  ): () => void {
    if (typeof EventSource === "undefined") {
      return () => {};
    }

    let closed = false;
    let source: EventSource | null = null;
    let retryTimer: ReturnType<typeof setTimeout> | null = null;
    let backoffMs = 1_000;

    const scheduleReconnect = (offlineAware: boolean) => {
      source?.close();
      source = null;
      if (closed) return;
      if (retryTimer) {
        clearTimeout(retryTimer);
        retryTimer = null;
      }
      this.setConnectionState(
        offlineAware && typeof navigator !== "undefined" && !navigator.onLine
          ? "offline"
          : "reconnecting",
      );
      onEvent({ type: "reconnecting", serverId: SERVER_ID });
      const wait = backoffMs;
      backoffMs = Math.min(30_000, backoffMs * 2);
      retryTimer = setTimeout(connect, wait);
    };

    const connect = () => {
      if (closed) return;
      const url = projectId
        ? `/v1/events/stream?project_id=${encodeURIComponent(projectId)}`
        : "/v1/events/stream";

      source = new EventSource(url, { withCredentials: true });

      source.onopen = () => {
        backoffMs = 1_000;
        this.setConnectionState("connected");
        onEvent({ type: "connected", serverId: SERVER_ID });
        void this.flushOutbox();
      };

      source.addEventListener("inbox_item", (ev) => {
        try {
          const item = JSON.parse((ev as MessageEvent).data) as InboxItem;
          onEvent({ type: "inbox_item", item, serverId: SERVER_ID });
        } catch {
          // Ignore malformed event
        }
      });

      source.addEventListener("inbox_cleared", (ev) => {
        try {
          const data = JSON.parse((ev as MessageEvent).data) as {
            ids?: string[];
          };
          onEvent({
            type: "inbox_cleared",
            clearedIds: Array.isArray(data?.ids) ? data.ids : [],
            serverId: SERVER_ID,
          });
        } catch {
          onEvent({ type: "inbox_cleared", clearedIds: [], serverId: SERVER_ID });
        }
      });

      source.addEventListener("server_shutdown", () => {
        scheduleReconnect(false);
      });

      source.addEventListener("revoked", () => {
        closed = true;
        if (retryTimer) {
          clearTimeout(retryTimer);
          retryTimer = null;
        }
        source?.close();
        onEvent({ type: "revoked", serverId: SERVER_ID });
      });

      source.onerror = () => {
        scheduleReconnect(true);
      };
    };

    connect();

    return () => {
      closed = true;
      if (retryTimer) clearTimeout(retryTimer);
      source?.close();
    };
  }
}

export function createPlatformTransport(): EstadoTransport {
  return new WebTransport();
}
