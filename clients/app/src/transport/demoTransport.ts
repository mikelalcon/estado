// Interactive in-memory Demo Transport for offline UI inspection & preview.

import {
  buildDemoOverview,
  createInitialDemoState,
  DEMO_AUTH,
  type DemoState,
} from "../lib/demoData";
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
import {
  ApiHttpError,
  type ClientCapabilities,
  type ConnectionState,
  type EstadoTransport,
  type ServerProfile,
  type StreamEvent,
} from "./types";

export class DemoTransport implements EstadoTransport {
  readonly capabilities: ClientCapabilities;
  readonly isDemo = true;

  private state: DemoState = createInitialDemoState();
  private listeners = new Set<() => void>();
  private servers: ServerProfile[] = [
    {
      id: "srv_demo_local",
      name: "local-macbook.estado",
      baseUrl: "http://127.0.0.1:8787",
      token: "demo_token_local",
      principalHandle: "mikel",
      lastConnectedMs: Date.now(),
    },
    {
      id: "srv_demo_team",
      name: "team-staging.estado.dev",
      baseUrl: "https://team-staging.estado.dev",
      token: "demo_token_team",
      principalHandle: "mikel",
      lastConnectedMs: Date.now() - 120_000,
    },
  ];
  private activeServerId: string | null = "srv_demo_local";

  constructor(baseCapabilities: ClientCapabilities) {
    this.capabilities = { ...baseCapabilities };
  }

  private recomputeInboxCounts(): void {
    this.state.inbox.counts = {
      blocking: this.state.inbox.blocking.length,
      ready_fyi: this.state.inbox.ready_fyi.length,
      background: this.state.inbox.background.length,
      total:
        this.state.inbox.blocking.length +
        this.state.inbox.ready_fyi.length +
        this.state.inbox.background.length,
    };
  }

  getConnectionState(): ConnectionState {
    return "demo";
  }

  getPendingOutboxCount(): number {
    return 0;
  }

  subscribeStatus(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  async flushOutbox(): Promise<number> {
    return 0;
  }

  listServers(): ServerProfile[] {
    return [...this.servers];
  }

  getActiveServerId(): string | null {
    return this.activeServerId;
  }

  setActiveServer(serverId: string | null): void {
    this.activeServerId = serverId;
    for (const fn of this.listeners) fn();
  }

  async pairRemoteServer(input: {
    baseUrl: string;
    code: string;
    name?: string;
  }): Promise<ServerProfile> {
    const profile: ServerProfile = {
      id: `srv_demo_${Date.now()}`,
      name: input.name || input.baseUrl.replace(/^https?:\/\//, ""),
      baseUrl: input.baseUrl || "https://paired.estado.local",
      token: `est_u_demo_${input.code.slice(0, 6)}`,
      principalHandle: "mikel",
      lastConnectedMs: Date.now(),
    };
    this.servers.push(profile);
    this.activeServerId = profile.id;
    for (const fn of this.listeners) fn();
    return profile;
  }

  removeServer(serverId: string): void {
    this.servers = this.servers.filter((s) => s.id !== serverId);
    if (this.activeServerId === serverId) {
      this.activeServerId = this.servers[0]?.id ?? null;
    }
    for (const fn of this.listeners) fn();
  }

  async getAggregatedInbox(): Promise<CalmInboxResponse> {
    return this.getInbox();
  }

  async getAuthProviders(): Promise<AuthProvidersResponse> {
    return {
      mode: "local_solo",
      bootstrap_required: false,
      providers: {
        local_auto: true,
        qr_pairing: true,
        device_code: true,
        passkey: true,
        github: true,
        google: true,
      },
      enabled_providers: [
        "local_auto",
        "qr_pairing",
        "device_code",
        "passkey",
        "github",
        "google",
      ],
    };
  }

  async getAuthMe(): Promise<AuthMeResponse | null> {
    return DEMO_AUTH;
  }

  async localBootstrap(): Promise<AuthMeResponse> {
    return DEMO_AUTH;
  }

  async logout(): Promise<void> {}

  async createPairingCode(): Promise<CreatePairResponse> {
    const code = "DEMO-9K4P-X7M2-Q8R1";
    const svg = `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 25 25" shape-rendering="crispEdges"><rect width="25" height="25" fill="#fff"/><rect x="2" y="2" width="7" height="7" fill="#000"/><rect x="3" y="3" width="5" height="5" fill="#fff"/><rect x="4" y="4" width="3" height="3" fill="#000"/><rect x="16" y="2" width="7" height="7" fill="#000"/><rect x="17" y="3" width="5" height="5" fill="#fff"/><rect x="18" y="4" width="3" height="3" fill="#000"/><rect x="2" y="16" width="7" height="7" fill="#000"/><rect x="3" y="17" width="5" height="5" fill="#fff"/><rect x="4" y="18" width="3" height="3" fill="#000"/><rect x="11" y="5" width="3" height="3" fill="#000"/><rect x="11" y="11" width="4" height="4" fill="#000"/><rect x="16" y="13" width="3" height="3" fill="#000"/><rect x="12" y="18" width="5" height="3" fill="#000"/><rect x="19" y="18" width="3" height="4" fill="#000"/></svg>`;
    return {
      code,
      pair_url: `http://127.0.0.1:8787/pair?code=${code}`,
      qr_svg: svg,
      expires_at_ms: Date.now() + 5 * 60_000,
    };
  }

  async previewInvite(): Promise<InvitePreviewResponse> {
    return {
      id: "inv_demo",
      server_role: "user",
      project_id: "prj_estado_v2",
      project_role: "member",
      suggested_handle: "alex",
      expires_at_ms: Date.now() + 86_400_000,
    };
  }

  async acceptInvite(): Promise<AuthMeResponse> {
    return DEMO_AUTH;
  }

  getOAuthStartUrl(provider: "github" | "google"): string {
    return `#demo-oauth-${provider}`;
  }

  async loginWithPasskey(): Promise<AuthMeResponse> {
    return DEMO_AUTH;
  }

  async listProjects(): Promise<Project[]> {
    return [...this.state.projects];
  }

  async getProjectOverview(projectId: string): Promise<ProjectOverviewResponse> {
    return buildDemoOverview(this.state, projectId);
  }

  async setProjectPaused(
    projectId: string,
    paused: boolean,
    reason?: string,
  ): Promise<Project> {
    const proj = this.state.projects.find((p) => p.id === projectId);
    if (!proj) throw new ApiHttpError(404, "Project not found");
    proj.paused = paused;
    proj.paused_reason = paused ? (reason || "Paused by owner") : null;
    proj.paused_at_ms = paused ? Date.now() : null;
    proj.updated_at_ms = Date.now();
    return { ...proj };
  }

  async searchProject(_projectId: string, query: string): Promise<SearchHit[]> {
    const q = query.trim().toLowerCase();
    if (!q) return [];
    const hits: SearchHit[] = [];
    for (const e of this.state.epics) {
      if (e.title.toLowerCase().includes(q) || e.outcome.toLowerCase().includes(q)) {
        hits.push({
          entity_kind: "epic",
          entity_id: e.id,
          code: `E${e.num}`,
          title: e.title,
          snippet: e.outcome,
          rank: 1,
        });
      }
    }
    for (const t of this.state.tasks) {
      if (
        t.title.toLowerCase().includes(q) ||
        t.description.toLowerCase().includes(q) ||
        t.code.toLowerCase().includes(q)
      ) {
        hits.push({
          entity_kind: "task",
          entity_id: t.id,
          code: `#${t.code}`,
          title: t.title,
          snippet: t.description || t.status_msg || t.status,
          rank: 2,
        });
      }
    }
    for (const qu of this.state.questions) {
      if (qu.title.toLowerCase().includes(q) || qu.why.toLowerCase().includes(q)) {
        hits.push({
          entity_kind: "question",
          entity_id: qu.id,
          code: `Q${qu.num}`,
          title: qu.title,
          snippet: qu.why,
          rank: 3,
        });
      }
    }
    return hits;
  }

  async completeMilestone(
    _projectId: string,
    milestoneId: string,
    force = false,
  ): Promise<Milestone> {
    const ms = this.state.milestones.find((m) => m.id === milestoneId);
    if (!ms) throw new ApiHttpError(404, "Milestone not found");
    const openEpics = this.state.epics.filter(
      (e) => e.milestone_id === milestoneId && e.status !== "done" && e.status !== "cancelled",
    );
    if (!force && openEpics.length > 0) {
      throw new ApiHttpError(
        409,
        `Milestone MS${ms.num} still has ${openEpics.length} open epic(s). Pass force=true to close anyway.`,
        "UNFINISHED_CHILDREN",
      );
    }
    ms.status = "done";
    ms.closed_at_ms = Date.now();
    return { ...ms };
  }

  async createEpic(
    projectId: string,
    input: {
      milestone_id?: string | null;
      title: string;
      outcome?: string;
      priority?: number;
    },
  ): Promise<Epic> {
    const nextNum =
      this.state.epics.reduce((acc, e) => Math.max(acc, e.num), 0) + 1;
    const epic: Epic = {
      id: `ep_${Date.now()}`,
      project_id: projectId,
      num: nextNum,
      milestone_id: input.milestone_id ?? null,
      title: input.title,
      outcome: input.outcome ?? "",
      description: "",
      status: "defined",
      priority: input.priority ?? 2,
      sort_order: nextNum,
      version: 1,
      created_at_ms: Date.now(),
      updated_at_ms: Date.now(),
      closed_at_ms: null,
    };
    this.state.epics.push(epic);
    return { ...epic };
  }

  async moveEpic(
    _projectId: string,
    epicId: string,
    milestoneId: string | null,
  ): Promise<Epic> {
    const epic = this.state.epics.find((e) => e.id === epicId);
    if (!epic) throw new ApiHttpError(404, "Epic not found");
    epic.milestone_id = milestoneId;
    epic.updated_at_ms = Date.now();
    return { ...epic };
  }

  async completeEpic(
    _projectId: string,
    epicId: string,
    force = false,
  ): Promise<Epic> {
    const epic = this.state.epics.find((e) => e.id === epicId);
    if (!epic) throw new ApiHttpError(404, "Epic not found");
    const openTasks = this.state.tasks.filter(
      (t) =>
        t.epic_id === epicId &&
        t.parent_task_id === null &&
        t.status !== "done" &&
        t.status !== "cancelled",
    );
    if (!force && openTasks.length > 0) {
      throw new ApiHttpError(
        409,
        `Epic E${epic.num} still has ${openTasks.length} unfinished task(s). Confirm force close to proceed.`,
        "UNFINISHED_CHILDREN",
      );
    }
    epic.status = "done";
    epic.closed_at_ms = Date.now();
    return { ...epic };
  }

  async createTask(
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
    const nextNum =
      this.state.tasks.reduce((acc, t) => Math.max(acc, t.task_num), 100) + 1;
    const task: Task = {
      id: `t_${nextNum}`,
      project_id: projectId,
      epic_id: input.epic_id ?? null,
      milestone_id: input.milestone_id ?? "ms_1",
      parent_task_id: null,
      task_num: nextNum,
      sub_num: null,
      code: String(nextNum),
      title: input.title,
      description: input.description ?? "",
      status: "defined",
      priority: input.priority ?? 2,
      size: input.size ?? "M",
      area_tags: [],
      pct: 0,
      status_msg: null,
      stall_reason: null,
      stall_question_id: null,
      assignee_principal_id: null,
      created_by_principal_id: DEMO_AUTH.principal.id,
      active_ms_accum: 0,
      blocked_ms_accum: 0,
      pace_drift_level: 0,
      branch: null,
      commit_sha: null,
      pr_url: null,
      no_commit: false,
      review_cycle: 0,
      harness_retry_count: 0,
      completed_at_ms: null,
      deleted_at_ms: null,
      version: 1,
      created_at_ms: Date.now(),
      updated_at_ms: Date.now(),
    };
    this.state.tasks.push(task);
    return { ...task };
  }

  async updateTask(
    _projectId: string,
    taskId: string,
    patch: Partial<
      Pick<Task, "title" | "description" | "epic_id" | "priority" | "size" | "pct">
    >,
  ): Promise<Task> {
    const t = this.state.tasks.find((x) => x.id === taskId);
    if (!t) throw new ApiHttpError(404, "Task not found");
    Object.assign(t, patch, { updated_at_ms: Date.now() });
    return { ...t };
  }

  async createSubtask(
    projectId: string,
    parentTaskId: string,
    input: { title: string; size?: TaskSize; priority?: number },
  ): Promise<Task> {
    const parent = this.state.tasks.find((t) => t.id === parentTaskId);
    if (!parent) throw new ApiHttpError(404, "Parent task not found");
    const siblings = this.state.tasks.filter(
      (t) => t.parent_task_id === parentTaskId,
    );
    const subNum = siblings.length + 1;
    const sub: Task = {
      ...parent,
      id: `${parentTaskId}_${subNum}_${Date.now()}`,
      project_id: projectId,
      parent_task_id: parentTaskId,
      sub_num: subNum,
      code: `${parent.task_num}.${subNum}`,
      title: input.title,
      description: "",
      status: "defined",
      priority: input.priority ?? parent.priority,
      size: input.size ?? "S",
      pct: 0,
      status_msg: null,
      stall_reason: null,
      stall_question_id: null,
      completed_at_ms: null,
      created_at_ms: Date.now(),
      updated_at_ms: Date.now(),
    };
    this.state.tasks.push(sub);
    return { ...sub };
  }

  async transitionTask(
    _projectId: string,
    taskId: string,
    status: TaskStatus,
    note?: string,
  ): Promise<Task> {
    const t = this.state.tasks.find((x) => x.id === taskId);
    if (!t) throw new ApiHttpError(404, "Task not found");
    t.status = status;
    if (status === "done") {
      t.pct = 100;
      t.completed_at_ms = Date.now();
    } else if (status === "defined") {
      t.pct = 0;
    } else if (t.pct >= 100) {
      t.pct = 99;
    }
    if (note) t.status_msg = note;
    t.updated_at_ms = Date.now();
    return { ...t };
  }

  async completeTask(
    _projectId: string,
    taskId: string,
    force = false,
  ): Promise<Task> {
    const t = this.state.tasks.find((x) => x.id === taskId);
    if (!t) throw new ApiHttpError(404, "Task not found");
    const openSubs = this.state.tasks.filter(
      (s) =>
        s.parent_task_id === taskId &&
        s.status !== "done" &&
        s.status !== "cancelled",
    );
    if (!force && openSubs.length > 0) {
      throw new ApiHttpError(
        409,
        `Task #${t.code} has ${openSubs.length} open subtask(s). Confirm force close to complete.`,
        "UNFINISHED_CHILDREN",
      );
    }
    t.status = "done";
    t.pct = 100;
    t.completed_at_ms = Date.now();
    t.updated_at_ms = Date.now();
    return { ...t };
  }

  async listQuestions(): Promise<Question[]> {
    return [...this.state.questions];
  }

  async listPickHistory(
    _projectId: string,
    questionId: string,
  ): Promise<PickHistoryEntry[]> {
    return [...(this.state.pickHistory[questionId] ?? [])];
  }

  async proposePick(
    _projectId: string,
    questionId: string,
    pickText: string,
    surePct: number,
    rationale?: string,
  ): Promise<Question> {
    const q = this.state.questions.find((x) => x.id === questionId);
    if (!q) throw new ApiHttpError(404, "Question not found");
    q.current_pick = pickText;
    q.current_pick_sure = surePct;
    q.updated_at_ms = Date.now();
    const list = this.state.pickHistory[questionId] ?? [];
    list.push({
      id: `ph_${Date.now()}`,
      project_id: q.project_id,
      question_id: q.id,
      principal_id: DEMO_AUTH.principal.id,
      pick_text: pickText,
      sure_pct: surePct,
      rationale: rationale ?? null,
      created_at_ms: Date.now(),
    });
    this.state.pickHistory[questionId] = list;
    return { ...q };
  }

  async answerQuestion(
    _projectId: string,
    questionId: string,
    summary: string,
  ): Promise<Question> {
    const q = this.state.questions.find((x) => x.id === questionId);
    if (!q) throw new ApiHttpError(404, "Question not found");
    q.state = "answered";
    q.answer_summary = summary;
    q.answered_by = DEMO_AUTH.principal.id;
    q.resolved_at_ms = Date.now();
    // Auto-clear matching inbox item and unstall linked task
    this.state.inbox.blocking = this.state.inbox.blocking.filter(
      (i) => i.entity_id !== questionId,
    );
    const linkedTask = this.state.tasks.find(
      (t) => t.stall_question_id === questionId,
    );
    if (linkedTask && linkedTask.status === "stalled") {
      linkedTask.status = "in_progress";
      linkedTask.stall_reason = null;
      linkedTask.status_msg = `Unblocked by Q${q.num}: ${summary}`;
      linkedTask.updated_at_ms = Date.now();
    }
    this.recomputeInboxCounts();
    return { ...q };
  }

  async listApprovals(
    _projectId: string,
    entityKind: EntityKind,
    entityId: string,
  ): Promise<Approval[]> {
    return this.state.approvals.filter(
      (a) => a.entity_kind === entityKind && a.entity_id === entityId,
    );
  }

  async recordApproval(
    projectId: string,
    entityKind: EntityKind,
    entityId: string,
    verdict: ApprovalVerdict,
    note?: string,
  ): Promise<Approval> {
    const apr: Approval = {
      id: `apr_${Date.now()}`,
      project_id: projectId,
      entity_kind: entityKind,
      entity_id: entityId,
      principal_id: DEMO_AUTH.principal.id,
      verdict,
      note: note ?? null,
      commit_sha: null,
      created_at_ms: Date.now(),
      updated_at_ms: Date.now(),
    };
    this.state.approvals.push(apr);
    this.state.inbox.blocking = this.state.inbox.blocking.filter(
      (i) => !(i.kind === "approval.requested" && i.entity_id === entityId),
    );
    if (entityKind === "task" && verdict === "approved") {
      const t = this.state.tasks.find((x) => x.id === entityId);
      if (t) {
        t.status = "done";
        t.pct = 100;
        t.completed_at_ms = Date.now();
      }
    }
    this.recomputeInboxCounts();
    return apr;
  }

  async getInbox(): Promise<CalmInboxResponse> {
    const tagServer = (item: typeof this.state.inbox.blocking[number]) =>
      this.capabilities.multiServer
        ? {
            ...item,
            server_id: item.server_id ?? "srv_demo_local",
            server_name: item.server_name ?? "local-macbook.estado",
          }
        : item;
    return {
      blocking: this.state.inbox.blocking.map(tagServer),
      ready_fyi: this.state.inbox.ready_fyi.map(tagServer),
      background: this.state.inbox.background.map(tagServer),
      counts: { ...this.state.inbox.counts },
    };
  }

  async ackInboxItem(itemId: string): Promise<void> {
    this.state.inbox.blocking = this.state.inbox.blocking.filter(
      (i) => i.id !== itemId,
    );
    this.state.inbox.ready_fyi = this.state.inbox.ready_fyi.filter(
      (i) => i.id !== itemId,
    );
    this.state.inbox.background = this.state.inbox.background.filter(
      (i) => i.id !== itemId,
    );
    this.recomputeInboxCounts();
  }

  async ackAllInbox(_projectId?: string, tier?: InboxTier): Promise<void> {
    if (!tier || tier === "ready_fyi") this.state.inbox.ready_fyi = [];
    if (!tier || tier === "background") this.state.inbox.background = [];
    if (tier === "blocking") this.state.inbox.blocking = [];
    this.recomputeInboxCounts();
  }

  async listRooms(): Promise<Room[]> {
    return [...this.state.rooms];
  }

  async createRoom(
    projectId: string,
    input: {
      slug: string;
      name: string;
      description?: string;
      coordinator_watch?: boolean;
    },
  ): Promise<Room> {
    const room: Room = {
      id: `rm_${Date.now()}`,
      project_id: projectId,
      slug: input.slug,
      name: input.name,
      description: input.description ?? "",
      coordinator_watch: Boolean(input.coordinator_watch),
      archived: false,
      created_at_ms: Date.now(),
      updated_at_ms: Date.now(),
    };
    this.state.rooms.push(room);
    return room;
  }

  async listThreads(_projectId: string, roomId?: string): Promise<Thread[]> {
    return this.state.threads.filter((t) => !roomId || t.room_id === roomId);
  }

  async createRoomThread(
    projectId: string,
    roomId: string,
    title: string,
  ): Promise<Thread> {
    const room = this.state.rooms.find((r) => r.id === roomId);
    const th: Thread = {
      id: `th_${Date.now()}`,
      project_id: projectId,
      scope_kind: "room",
      room_id: roomId,
      entity_kind: null,
      entity_id: null,
      title,
      root_message_id: null,
      promoted_entity_kind: null,
      promoted_entity_id: null,
      status: "open",
      next_msg_seq: 1,
      created_by: DEMO_AUTH.principal.id,
      created_at_ms: Date.now(),
      updated_at_ms: Date.now(),
      last_message_at_ms: null,
    };
    this.state.threads.unshift(th);
    this.state.messages[th.id] = [];
    const subs: ThreadSubscription[] = [
      {
        thread_id: th.id,
        principal_id: DEMO_AUTH.principal.id,
        state: "subscribed",
        reason: "authored",
        last_read_message_id: null,
        last_read_seq: 0,
        created_at_ms: Date.now(),
        updated_at_ms: Date.now(),
      },
    ];
    if (room?.coordinator_watch) {
      const coord = this.state.agents.find((a) => a.is_coordinator);
      if (coord) {
        subs.push({
          thread_id: th.id,
          principal_id: coord.principal_id,
          state: "subscribed",
          reason: "coordinator_watch",
          last_read_message_id: null,
          last_read_seq: 0,
          created_at_ms: Date.now(),
          updated_at_ms: Date.now(),
        });
      }
    }
    this.state.subscriptions[th.id] = subs;
    return th;
  }

  async ensureEntityThread(
    projectId: string,
    entityKind: EntityKind,
    entityId: string,
  ): Promise<Thread> {
    const existing = this.state.threads.find(
      (t) =>
        t.scope_kind === "entity" &&
        t.entity_kind === entityKind &&
        t.entity_id === entityId,
    );
    if (existing) return existing;
    const th: Thread = {
      id: `th_ent_${entityKind}_${entityId}`,
      project_id: projectId,
      scope_kind: "entity",
      room_id: null,
      entity_kind: entityKind,
      entity_id: entityId,
      title: `${entityKind.toUpperCase()} ${entityId}`,
      root_message_id: null,
      promoted_entity_kind: null,
      promoted_entity_id: null,
      status: "open",
      next_msg_seq: 1,
      created_by: DEMO_AUTH.principal.id,
      created_at_ms: Date.now(),
      updated_at_ms: Date.now(),
      last_message_at_ms: null,
    };
    this.state.threads.push(th);
    this.state.messages[th.id] = [];
    this.state.subscriptions[th.id] = [
      {
        thread_id: th.id,
        principal_id: DEMO_AUTH.principal.id,
        state: "subscribed",
        reason: "authored",
        last_read_message_id: null,
        last_read_seq: 0,
        created_at_ms: Date.now(),
        updated_at_ms: Date.now(),
      },
    ];
    return th;
  }

  async listMessages(_projectId: string, threadId: string): Promise<Message[]> {
    return [...(this.state.messages[threadId] ?? [])];
  }

  async postMessage(
    projectId: string,
    threadId: string,
    body: string,
    replyToMessageId?: string,
  ): Promise<Message> {
    const list = this.state.messages[threadId] ?? [];
    const mentions: string[] = [];
    for (const a of this.state.agents) {
      const slug = a.handle.split("/")[1] ?? a.handle;
      if (
        body.toLowerCase().includes(`@${slug.toLowerCase()}`) ||
        body.toLowerCase().includes(`@${a.handle.toLowerCase()}`) ||
        (a.is_coordinator && body.toLowerCase().includes("@coordinator"))
      ) {
        mentions.push(a.principal_id);
        const subs = this.state.subscriptions[threadId] ?? [];
        if (!subs.some((s) => s.principal_id === a.principal_id)) {
          subs.push({
            thread_id: threadId,
            principal_id: a.principal_id,
            state: "subscribed",
            reason: "mentioned",
            last_read_message_id: null,
            last_read_seq: 0,
            created_at_ms: Date.now(),
            updated_at_ms: Date.now(),
          });
          this.state.subscriptions[threadId] = subs;
        }
      }
    }

    const msg: Message = {
      id: `msg_${Date.now()}`,
      project_id: projectId,
      thread_id: threadId,
      seq_in_thread: list.length + 1,
      author_principal_id: DEMO_AUTH.principal.id,
      on_behalf_of_principal_id: null,
      body,
      mentions,
      reply_to_message_id: replyToMessageId ?? null,
      promoted_to_kind: null,
      promoted_to_id: null,
      edited_at_ms: null,
      deleted_at_ms: null,
      created_at_ms: Date.now(),
    };
    list.push(msg);
    this.state.messages[threadId] = list;
    return msg;
  }

  async listThreadSubscriptions(
    _projectId: string,
    threadId: string,
  ): Promise<ThreadSubscription[]> {
    return [...(this.state.subscriptions[threadId] ?? [])];
  }

  async updateThreadSubscription(
    _projectId: string,
    threadId: string,
    state: "subscribed" | "muted",
  ): Promise<ThreadSubscription> {
    const list = this.state.subscriptions[threadId] ?? [];
    let sub = list.find((s) => s.principal_id === DEMO_AUTH.principal.id);
    if (!sub) {
      sub = {
        thread_id: threadId,
        principal_id: DEMO_AUTH.principal.id,
        state,
        reason: "added",
        last_read_message_id: null,
        last_read_seq: 0,
        created_at_ms: Date.now(),
        updated_at_ms: Date.now(),
      };
      list.push(sub);
    } else {
      sub.state = state;
      sub.updated_at_ms = Date.now();
    }
    this.state.subscriptions[threadId] = list;
    return { ...sub };
  }

  async promoteMessage(
    projectId: string,
    messageId: string,
    targetKind: EntityKind,
    title: string,
  ): Promise<{ entity_kind: EntityKind; entity_id: string }> {
    let createdId = `${targetKind}_${Date.now()}`;
    if (targetKind === "task") {
      const t = await this.createTask(projectId, { title });
      createdId = `#${t.code}`;
    } else if (targetKind === "epic") {
      const e = await this.createEpic(projectId, { title });
      createdId = `E${e.num}`;
    } else if (targetKind === "question") {
      const nextNum =
        this.state.questions.reduce((acc, q) => Math.max(acc, q.num), 12) + 1;
      const q: Question = {
        id: `q_${nextNum}`,
        project_id: projectId,
        num: nextNum,
        task_id: null,
        epic_id: null,
        title,
        why: "Promoted from room thread",
        body: "",
        options: [],
        state: "open",
        priority: 1,
        blocking: false,
        current_pick: null,
        current_pick_sure: null,
        current_pick_by: null,
        answer_summary: null,
        answered_by: null,
        retire_reason: null,
        asked_by: DEMO_AUTH.principal.id,
        version: 1,
        created_at_ms: Date.now(),
        updated_at_ms: Date.now(),
        resolved_at_ms: null,
      };
      this.state.questions.push(q);
      createdId = `Q${q.num}`;
    } else if (targetKind === "decision") {
      createdId = `D${Math.floor(15 + Math.random() * 50)}`;
    }

    for (const list of Object.values(this.state.messages)) {
      const m = list.find((x) => x.id === messageId);
      if (m) {
        m.promoted_to_kind = targetKind;
        m.promoted_to_id = createdId;
      }
    }
    return { entity_kind: targetKind, entity_id: createdId };
  }

  async listAgents(): Promise<AgentRosterEntry[]> {
    return this.state.agents.map((a) => ({
      ...a,
      telemetry: a.telemetry ? { ...a.telemetry } : null,
    }));
  }

  async listTelemetry(): Promise<AgentTelemetry[]> {
    return this.state.agents
      .map((a) => a.telemetry)
      .filter((t): t is AgentTelemetry => t !== null);
  }

  async updateAgentPool(
    _projectId: string,
    principalId: string,
    poolMode: PoolMode,
    maxConcurrentTasks?: number,
  ): Promise<void> {
    const ag = this.state.agents.find((a) => a.principal_id === principalId);
    if (!ag) return;
    ag.pool_mode = poolMode;
    if (maxConcurrentTasks !== undefined) {
      ag.max_concurrent_tasks = maxConcurrentTasks;
    }
  }

  async reassignCoordinator(
    _projectId: string,
    agentPrincipalId: string,
  ): Promise<void> {
    for (const ag of this.state.agents) {
      if (ag.principal_id === agentPrincipalId) {
        ag.is_coordinator = true;
        ag.role_profile = "coordinator";
      } else if (ag.is_coordinator) {
        ag.is_coordinator = false;
        if (ag.role_profile === "coordinator") ag.role_profile = "worker";
      }
    }
  }

  async runPatrol(): Promise<{ skipped: boolean }> {
    return { skipped: false };
  }

  async listInsights(): Promise<InsightReport[]> {
    return [...this.state.insights];
  }

  subscribeEvents(
    _projectId: string | undefined,
    onEvent: (ev: StreamEvent) => void,
  ): () => void {
    onEvent({ type: "connected" });
    return () => {};
  }
}
