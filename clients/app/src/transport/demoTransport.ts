// Interactive in-memory Demo Transport for offline UI inspection & preview.

import {
  buildDemoOverview,
  createInitialDemoState,
  DEMO_AUTH,
  type DemoState,
} from "../lib/demoData";
import type {
  AgentRoleProfile,
  AgentRosterEntry,
  AgentTelemetry,
  Approval,
  ApprovalVerdict,
  AuthMeResponse,
  AuthProvidersResponse,
  CalmInboxResponse,
  CodeMode,
  CompiledHarness,
  CreateInviteResponse,
  CreatePairResponse,
  CredentialRecord,
  DeliveryMode,
  EntityKind,
  Epic,
  HarnessPresetEntry,
  InboundTrustPolicy,
  InboxTier,
  InsightReport,
  InvitePreviewResponse,
  JoinAgentResponse,
  Message,
  Milestone,
  MintAgentTokenResponse,
  PickHistoryEntry,
  PolicyLayer,
  PoolMode,
  Project,
  ProjectHarnessResponse,
  ProjectMembership,
  ProjectOverviewResponse,
  ProjectRole,
  PutHarnessLayerResponse,
  Question,
  RevokeCredentialResponse,
  Room,
  RunAnalystResponse,
  SearchHit,
  ServerRole,
  StoredPolicyLayer,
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
  private memberships: ProjectMembership[] = [...DEMO_AUTH.memberships];
  private credentials: CredentialRecord[] = [
    {
      id: "cred_demo_local",
      principal_id: DEMO_AUTH.principal.id,
      owner_principal_id: null,
      kind: "local_auto",
      token_prefix: "est_u_demo01",
      name: "local-solo",
      scopes: ["project:read", "project:write"],
      project_id: null,
      session_id: null,
      parent_session_id: null,
      sliding_ttl_secs: 30 * 86_400,
      idle_expires_at_ms: Date.now() + 30 * 86_400_000,
      absolute_expires_at_ms: Date.now() + 90 * 86_400_000,
      last_used_at_ms: Date.now() - 60_000,
      revoked_at_ms: null,
      revoked_by: null,
      created_at_ms: Date.now() - 240 * 3_600_000,
    },
    {
      id: "cred_demo_owl",
      principal_id: "pr_agy_owl",
      owner_principal_id: DEMO_AUTH.principal.id,
      kind: "agent_session",
      token_prefix: "est_a_owl92a",
      name: "agent_session:mikel/agy-owl",
      scopes: ["project:read", "agent:work"],
      project_id: "prj_estado_v2",
      session_id: "sess_owl_01",
      parent_session_id: null,
      sliding_ttl_secs: 14 * 86_400,
      idle_expires_at_ms: Date.now() + 14 * 86_400_000,
      absolute_expires_at_ms: Date.now() + 14 * 86_400_000,
      last_used_at_ms: Date.now() - 120_000,
      revoked_at_ms: null,
      revoked_by: null,
      created_at_ms: Date.now() - 24 * 3_600_000,
    },
  ];
  private harnessLayers: Record<string, StoredPolicyLayer[]> = {};
  private demoPresets: HarnessPresetEntry[] = [
    {
      id: "minimal",
      description: "Deterministic test verification before task completion.",
      yaml: `version: 1\nauto_complete_on_pass: true\nmax_gate_retries: 3\nrules:\n  - id: deterministic-tests\n    name: Run test suite\n    scope:\n      entity_kinds: [task, subtask]\n    gate:\n      kind: deterministic_check\n      commands: ["cargo test"]\n      require_github_ci: false\n    required: true\n    locked: false\n`,
      policy: {
        version: 1,
        auto_complete_on_pass: true,
        max_gate_retries: 3,
        rules: [
          {
            id: "deterministic-tests",
            name: "Run test suite",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "deterministic_check",
              commands: ["cargo test"],
              require_github_ci: false,
            },
            required: true,
            locked: false,
          },
        ],
      },
      compiled: {
        version: 1,
        auto_complete_on_pass: true,
        max_gate_retries: 3,
        rules: [
          {
            id: "deterministic-tests",
            name: "Run test suite",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "deterministic_check",
              commands: ["cargo test"],
              require_github_ci: false,
            },
            required: true,
            locked: false,
          },
        ],
        locked_rule_ids: [],
        locked_max_gate_retries: null,
        applied_layers: ["server_preset"],
      },
    },
    {
      id: "solo_subagent_review",
      description:
        "Deterministic tests plus an independent distinct-session read-only subagent review.",
      yaml: `version: 1\nauto_complete_on_pass: true\nmax_gate_retries: 3\nrules:\n  - id: deterministic-tests\n    name: Run test suite\n    scope:\n      entity_kinds: [task, subtask]\n    gate:\n      kind: deterministic_check\n      commands: ["cargo test"]\n      require_github_ci: false\n    required: true\n    locked: false\n  - id: subagent-review\n    name: Independent subagent review\n    scope:\n      entity_kinds: [task, subtask]\n    gate:\n      kind: independent_review\n      independence: distinct_session\n      require_subagent_ro: true\n    required: true\n    locked: false\n`,
      policy: {
        version: 1,
        auto_complete_on_pass: true,
        max_gate_retries: 3,
        rules: [
          {
            id: "deterministic-tests",
            name: "Run test suite",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "deterministic_check",
              commands: ["cargo test"],
              require_github_ci: false,
            },
            required: true,
            locked: false,
          },
          {
            id: "subagent-review",
            name: "Independent subagent review",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "independent_review",
              independence: "distinct_session",
              require_subagent_ro: true,
            },
            required: true,
            locked: false,
          },
        ],
      },
      compiled: {
        version: 1,
        auto_complete_on_pass: true,
        max_gate_retries: 3,
        rules: [
          {
            id: "deterministic-tests",
            name: "Run test suite",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "deterministic_check",
              commands: ["cargo test"],
              require_github_ci: false,
            },
            required: true,
            locked: false,
          },
          {
            id: "subagent-review",
            name: "Independent subagent review",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "independent_review",
              independence: "distinct_session",
              require_subagent_ro: true,
            },
            required: true,
            locked: false,
          },
        ],
        locked_rule_ids: [],
        locked_max_gate_retries: null,
        applied_layers: ["server_preset"],
      },
    },
    {
      id: "team_peer_review",
      description:
        "Deterministic CI, distinct-owner peer review, and small-PR merge gate on tasks/subtasks.",
      yaml: `version: 1\nauto_complete_on_pass: true\nmax_gate_retries: 3\nrules:\n  - id: deterministic-ci\n    name: CI deterministic check\n    scope:\n      entity_kinds: [task, subtask]\n    gate:\n      kind: deterministic_check\n      commands: ["cargo test"]\n      require_github_ci: true\n    required: true\n    locked: false\n  - id: team-peer-review\n    name: Distinct-owner peer review\n    scope:\n      entity_kinds: [task, subtask]\n    gate:\n      kind: independent_review\n      independence: distinct_owner\n      require_subagent_ro: false\n    required: true\n    locked: false\n  - id: small-pr-merge\n    name: Small PR merge\n    scope:\n      entity_kinds: [task, subtask]\n    gate:\n      kind: pr_merge\n      trigger: manual\n      require_small_pr: true\n    required: true\n    locked: false\n`,
      policy: {
        version: 1,
        auto_complete_on_pass: true,
        max_gate_retries: 3,
        rules: [
          {
            id: "deterministic-ci",
            name: "CI deterministic check",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "deterministic_check",
              commands: ["cargo test"],
              require_github_ci: true,
            },
            required: true,
            locked: false,
          },
          {
            id: "team-peer-review",
            name: "Distinct-owner peer review",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "independent_review",
              independence: "distinct_owner",
              require_subagent_ro: false,
            },
            required: true,
            locked: false,
          },
          {
            id: "small-pr-merge",
            name: "Small PR merge",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "pr_merge",
              trigger: "manual",
              require_small_pr: true,
            },
            required: true,
            locked: false,
          },
        ],
      },
      compiled: {
        version: 1,
        auto_complete_on_pass: true,
        max_gate_retries: 3,
        rules: [
          {
            id: "deterministic-ci",
            name: "CI deterministic check",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "deterministic_check",
              commands: ["cargo test"],
              require_github_ci: true,
            },
            required: true,
            locked: false,
          },
          {
            id: "team-peer-review",
            name: "Distinct-owner peer review",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "independent_review",
              independence: "distinct_owner",
              require_subagent_ro: false,
            },
            required: true,
            locked: false,
          },
          {
            id: "small-pr-merge",
            name: "Small PR merge",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "pr_merge",
              trigger: "manual",
              require_small_pr: true,
            },
            required: true,
            locked: false,
          },
        ],
        locked_rule_ids: [],
        locked_max_gate_retries: null,
        applied_layers: ["server_preset"],
      },
    },
    {
      id: "multi_specialist",
      description:
        "Deterministic tests, parallel security/reliability/architecture specialist fan-out, and human sign-off for P0/P1 work.",
      yaml: `version: 1\nauto_complete_on_pass: true\nmax_gate_retries: 3\nrules:\n  - id: deterministic-tests\n    name: Run test suite\n    scope:\n      entity_kinds: [task, subtask]\n    gate:\n      kind: deterministic_check\n      commands: ["cargo test"]\n      require_github_ci: false\n    required: true\n    locked: false\n  - id: specialist-pipeline\n    name: Parallel specialist review pipeline\n    scope:\n      entity_kinds: [task, subtask]\n    gate:\n      kind: specialist_pipeline\n      specialists: [security, reliability, architecture]\n      spawn_fix_subtasks: true\n    required: true\n    locked: false\n  - id: high-priority-human-approval\n    name: Human approval for P0/P1 work\n    scope:\n      entity_kinds: [task, subtask]\n      min_priority: 1\n    gate:\n      kind: human_approval\n      min_approvals: 1\n      require_project_admin: false\n    required: true\n    locked: false\n`,
      policy: {
        version: 1,
        auto_complete_on_pass: true,
        max_gate_retries: 3,
        rules: [
          {
            id: "deterministic-tests",
            name: "Run test suite",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "deterministic_check",
              commands: ["cargo test"],
              require_github_ci: false,
            },
            required: true,
            locked: false,
          },
          {
            id: "specialist-pipeline",
            name: "Parallel specialist review pipeline",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "specialist_pipeline",
              specialists: ["security", "reliability", "architecture"],
              spawn_fix_subtasks: true,
            },
            required: true,
            locked: false,
          },
          {
            id: "high-priority-human-approval",
            name: "Human approval for P0/P1 work",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: 1,
              min_size: null,
            },
            gate: {
              kind: "human_approval",
              min_approvals: 1,
              require_project_admin: false,
            },
            required: true,
            locked: false,
          },
        ],
      },
      compiled: {
        version: 1,
        auto_complete_on_pass: true,
        max_gate_retries: 3,
        rules: [
          {
            id: "deterministic-tests",
            name: "Run test suite",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "deterministic_check",
              commands: ["cargo test"],
              require_github_ci: false,
            },
            required: true,
            locked: false,
          },
          {
            id: "specialist-pipeline",
            name: "Parallel specialist review pipeline",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: null,
              min_size: null,
            },
            gate: {
              kind: "specialist_pipeline",
              specialists: ["security", "reliability", "architecture"],
              spawn_fix_subtasks: true,
            },
            required: true,
            locked: false,
          },
          {
            id: "high-priority-human-approval",
            name: "Human approval for P0/P1 work",
            scope: {
              entity_kinds: ["task", "subtask"],
              path_globs: [],
              area_tags: [],
              min_priority: 1,
              min_size: null,
            },
            gate: {
              kind: "human_approval",
              min_approvals: 1,
              require_project_admin: false,
            },
            required: true,
            locked: false,
          },
        ],
        locked_rule_ids: [],
        locked_max_gate_retries: null,
        applied_layers: ["server_preset"],
      },
    },
  ];
  private compiledHarnessByProject: Record<string, CompiledHarness> = {};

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

  async createProject(input: {
    slug: string;
    name: string;
    description?: string;
    code_mode?: CodeMode;
    inbound_trust_policy?: InboundTrustPolicy;
  }): Promise<Project> {
    const now = Date.now();
    const proj: Project = {
      id: `prj_${now}`,
      slug: input.slug,
      name: input.name,
      description: input.description ?? "",
      root_path: null,
      code_mode: input.code_mode ?? "local_git",
      paused: false,
      paused_reason: null,
      paused_at_ms: null,
      patrol_interval_secs: 30,
      inbound_trust_policy: input.inbound_trust_policy ?? "project_members_only",
      max_gate_retries: 3,
      version: 1,
      created_at_ms: now,
      updated_at_ms: now,
    };
    this.state.projects.push(proj);
    this.memberships.push({
      project_id: proj.id,
      principal_id: DEMO_AUTH.principal.id,
      role: "project_admin",
      added_by: DEMO_AUTH.principal.id,
      created_at_ms: now,
    });
    return { ...proj };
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

  async createMilestone(
    projectId: string,
    input: {
      slug: string;
      title: string;
      description?: string;
      target_date?: string | null;
    },
  ): Promise<Milestone> {
    const existing = this.state.milestones.filter(
      (m) => m.project_id === projectId,
    );
    const nextNum = existing.reduce((acc, m) => Math.max(acc, m.num), 0) + 1;
    const now = Date.now();
    const ms: Milestone = {
      id: `ms_${now}`,
      project_id: projectId,
      num: nextNum,
      slug: input.slug,
      title: input.title,
      description: input.description ?? "",
      target_date: input.target_date ?? null,
      status: "open",
      sort_order: nextNum,
      version: 1,
      created_at_ms: now,
      updated_at_ms: now,
      closed_at_ms: null,
    };
    this.state.milestones.push(ms);
    return { ...ms };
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

  async listQuestions(projectId: string): Promise<Question[]> {
    return this.state.questions.filter((q) => q.project_id === projectId);
  }

  async askQuestion(
    projectId: string,
    input: {
      title: string;
      why?: string;
      body?: string;
      task_id?: string | null;
      priority?: number;
      blocking?: boolean;
      pick?: [string, number] | null;
    },
  ): Promise<Question> {
    const nextNum =
      this.state.questions.reduce((acc, q) => Math.max(acc, q.num), 0) + 1;
    const now = Date.now();
    const q: Question = {
      id: `q_${nextNum}_${now}`,
      project_id: projectId,
      num: nextNum,
      task_id: input.task_id ?? null,
      epic_id: null,
      title: input.title,
      why: input.why ?? "",
      body: input.body ?? "",
      options: [],
      state: "open",
      priority: input.priority ?? 1,
      blocking: input.blocking ?? true,
      current_pick: input.pick ? input.pick[0] : null,
      current_pick_sure: input.pick ? input.pick[1] : null,
      current_pick_by: input.pick ? DEMO_AUTH.principal.id : null,
      answer_summary: null,
      answered_by: null,
      retire_reason: null,
      asked_by: DEMO_AUTH.principal.id,
      version: 1,
      created_at_ms: now,
      updated_at_ms: now,
      resolved_at_ms: null,
    };
    this.state.questions.unshift(q);
    if (q.blocking) {
      this.state.inbox.blocking.unshift({
        id: `inb_q_${now}`,
        project_id: projectId,
        recipient_principal_id: DEMO_AUTH.principal.id,
        tier: "blocking",
        kind: "question.asked",
        entity_kind: "question",
        entity_id: q.id,
        thread_id: null,
        message_id: null,
        payload: {
          question_id: q.id,
          code: `Q${q.num}`,
          title: q.title,
          why: q.why,
          current_pick: q.current_pick,
          current_pick_sure: q.current_pick_sure,
          asked_by_handle: DEMO_AUTH.principal.handle,
        },
        dedupe_key: `q:${q.id}`,
        created_at_ms: now,
        delivered_at_ms: null,
        read_at_ms: null,
        acked_at_ms: null,
      });
      this.recomputeInboxCounts();
    }
    return { ...q };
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

  async listAgents(projectId: string): Promise<AgentRosterEntry[]> {
    return this.state.agents
      .filter((a) => a.project_id === projectId && a.active)
      .map((a) => ({
        ...a,
        telemetry: a.telemetry ? { ...a.telemetry } : null,
      }));
  }

  async joinAgent(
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
    const slug = input.slug.trim().toLowerCase().replace(/[^a-z0-9_-]/g, "-");
    const handle = `${DEMO_AUTH.principal.handle}/${slug || "agent"}`;
    const now = Date.now();
    const pid = `pr_agent_${now}`;
    const token = `est_a_demo_${Math.random().toString(36).slice(2, 14)}${Math.random().toString(36).slice(2, 10)}`;
    const entry: AgentRosterEntry = {
      project_id: projectId,
      principal_id: pid,
      handle,
      display_name: input.display_name?.trim() || handle,
      owner_principal_id: DEMO_AUTH.principal.id,
      tool: input.tool || "agy",
      role_profile: input.role_profile ?? "worker",
      is_coordinator: input.role_profile === "coordinator",
      pool_mode: input.pool_mode ?? "owner_pool",
      max_concurrent_tasks: input.max_concurrent_tasks ?? 1,
      min_quota_pct: input.min_quota_pct ?? null,
      capabilities: input.capabilities ?? [],
      delivery_mode: input.delivery_mode ?? "push",
      session_id: null,
      worktree_path: null,
      active: true,
      joined_at_ms: now,
      left_at_ms: null,
      active_lease_count: 0,
      telemetry: {
        principal_id: pid,
        project_id: projectId,
        presence_state:
          input.delivery_mode === "pull_only" ? "pull_only" : "listening",
        delivery_mode: input.delivery_mode ?? "push",
        short_term_pct: 100,
        short_term_resets_at_ms: null,
        long_term_pct: 100,
        long_term_resets_at_ms: null,
        quota_state: "ok",
        current_task_id: null,
        approval_summary: null,
        approval_since_ms: null,
        approval_source: null,
        last_heartbeat_at_ms: now,
        updated_at_ms: now,
      },
    };
    this.state.agents.push(entry);
    this.credentials.push({
      id: `cred_${now}`,
      principal_id: pid,
      owner_principal_id: DEMO_AUTH.principal.id,
      kind: "agent_session",
      token_prefix: token.slice(0, 12),
      name: `agent_session:${handle}`,
      scopes: ["project:read", "agent:work"],
      project_id: projectId,
      session_id: null,
      parent_session_id: null,
      sliding_ttl_secs: 14 * 86_400,
      idle_expires_at_ms: now + 14 * 86_400_000,
      absolute_expires_at_ms: now + 14 * 86_400_000,
      last_used_at_ms: null,
      revoked_at_ms: null,
      revoked_by: null,
      created_at_ms: now,
    });
    return { agent: entry, token };
  }

  async leaveAgent(projectId: string, principalId: string): Promise<void> {
    this.state.agents = this.state.agents.filter(
      (a) => !(a.project_id === projectId && a.principal_id === principalId),
    );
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

  // --- Settings / Governance (Demo Mode) ---

  async listMembers(projectId: string): Promise<ProjectMembership[]> {
    return this.memberships.filter((m) => m.project_id === projectId);
  }

  async upsertMember(
    projectId: string,
    principalId: string,
    role: ProjectRole,
  ): Promise<ProjectMembership> {
    const existing = this.memberships.find(
      (m) => m.project_id === projectId && m.principal_id === principalId,
    );
    if (existing) {
      existing.role = role;
      return { ...existing };
    }
    const created: ProjectMembership = {
      project_id: projectId,
      principal_id: principalId,
      role,
      added_by: DEMO_AUTH.principal.id,
      created_at_ms: Date.now(),
    };
    this.memberships.push(created);
    return { ...created };
  }

  async removeMember(
    projectId: string,
    principalId: string,
  ): Promise<{ removed: boolean; closed_streams: number }> {
    const before = this.memberships.length;
    this.memberships = this.memberships.filter(
      (m) => !(m.project_id === projectId && m.principal_id === principalId),
    );
    return { removed: this.memberships.length < before, closed_streams: 1 };
  }

  async createInvite(input: {
    server_role?: ServerRole;
    project_id?: string;
    project_role?: ProjectRole;
    suggested_handle?: string;
  }): Promise<CreateInviteResponse> {
    const now = Date.now();
    const token = `inv_demo_${Math.random().toString(36).slice(2, 14)}`;
    return {
      invite: {
        id: `inv_${now}`,
        server_role: input.server_role ?? "user",
        project_id: input.project_id ?? null,
        project_role: input.project_role ?? (input.project_id ? "member" : null),
        suggested_handle: input.suggested_handle ?? null,
        email_hint: null,
        created_by: DEMO_AUTH.principal.id,
        expires_at_ms: now + 7 * 86_400_000,
        consumed_at_ms: null,
        consumed_by: null,
        created_at_ms: now,
      },
      invite_token: token,
      invite_url: `http://127.0.0.1:8787/invite?token=${encodeURIComponent(token)}`,
    };
  }

  async listCredentials(): Promise<CredentialRecord[]> {
    return this.credentials.map((c) => ({ ...c }));
  }

  async mintAgentPat(input: {
    name: string;
    project_id?: string;
    subagent_ro?: boolean;
  }): Promise<MintAgentTokenResponse> {
    const now = Date.now();
    const token = `est_a_pat_${Math.random().toString(36).slice(2, 16)}`;
    const cred: CredentialRecord = {
      id: `cred_${now}`,
      principal_id: DEMO_AUTH.principal.id,
      owner_principal_id: DEMO_AUTH.principal.id,
      kind: input.subagent_ro ? "subagent_ro" : "agent_pat",
      token_prefix: token.slice(0, 12),
      name: input.name,
      scopes: input.subagent_ro
        ? ["project:read", "agent:observe"]
        : ["project:read", "agent:work"],
      project_id: input.project_id ?? null,
      session_id: null,
      parent_session_id: null,
      sliding_ttl_secs: input.subagent_ro ? 3600 : 30 * 86_400,
      idle_expires_at_ms: now + (input.subagent_ro ? 3_600_000 : 30 * 86_400_000),
      absolute_expires_at_ms:
        now + (input.subagent_ro ? 3_600_000 : 30 * 86_400_000),
      last_used_at_ms: null,
      revoked_at_ms: null,
      revoked_by: null,
      created_at_ms: now,
    };
    this.credentials.unshift(cred);
    return { credential: { ...cred }, token };
  }

  async revokeCredential(id: string): Promise<RevokeCredentialResponse> {
    const cred = this.credentials.find((c) => c.id === id);
    if (!cred) return { revoked: false, closed_streams: 0 };
    cred.revoked_at_ms = Date.now();
    cred.revoked_by = DEMO_AUTH.principal.id;
    return { revoked: true, closed_streams: 1 };
  }

  async listHarnessPresets(): Promise<HarnessPresetEntry[]> {
    return this.demoPresets;
  }

  async getProjectHarness(projectId: string): Promise<ProjectHarnessResponse> {
    const layers = this.harnessLayers[projectId] ?? [];
    const compiled =
      this.compiledHarnessByProject[projectId] ??
      this.demoPresets[1].compiled;
    return { layers: [...layers], compiled };
  }

  async putProjectHarness(
    projectId: string,
    layer: PolicyLayer,
    yaml: string,
  ): Promise<PutHarnessLayerResponse> {
    const now = Date.now();
    const stored: StoredPolicyLayer = {
      id: `hl_${layer}_${now}`,
      project_id: projectId,
      layer,
      locked: layer === "org_baseline",
      yaml_text: yaml,
      trusted_source: "project_admin",
      updated_by: DEMO_AUTH.principal.id,
      updated_at_ms: now,
    };
    const prev = (this.harnessLayers[projectId] ?? []).filter(
      (l) => l.layer !== layer,
    );
    prev.push(stored);
    this.harnessLayers[projectId] = prev;
    const matchedPreset = this.demoPresets.find((p) => p.yaml.trim() === yaml.trim());
    const compiled: CompiledHarness = matchedPreset
      ? { ...matchedPreset.compiled, applied_layers: [layer] }
      : {
          ...(this.compiledHarnessByProject[projectId] ??
            this.demoPresets[0].compiled),
          applied_layers: [layer],
        };
    this.compiledHarnessByProject[projectId] = compiled;
    return { layer: stored, compiled };
  }

  async joinAnalyst(
    projectId: string,
    input: { slug: string; tool?: string },
  ): Promise<JoinAgentResponse> {
    return this.joinAgent(projectId, {
      slug: input.slug || "analyst",
      tool: input.tool || "claude",
      role_profile: "analyst",
      pool_mode: "manual",
      delivery_mode: "push",
      max_concurrent_tasks: 1,
      capabilities: ["analyst"],
    });
  }

  async runAnalyst(
    _projectId: string,
    trigger: "manual" | "scheduled" = "manual",
  ): Promise<RunAnalystResponse> {
    const now = Date.now();
    const report: InsightReport = {
      id: `rep_${now}`,
      title: `On-Demand Performance Review (${trigger})`,
      summary:
        "Deterministic 7-suite performance audit completed across active tasks, review cycles, and human Q# latency.",
      created_at_ms: now,
      metrics: [
        { label: "Open Blocking Q#", value: String(this.state.questions.filter((q) => q.state === "open" && q.blocking).length), tone: "ok" },
        { label: "First-Pass Approval", value: "88%", tone: "ok" },
        { label: "Scope Creep", value: "+12%", tone: "ok" },
      ],
      recommendations: [
        {
          id: `rec_${now}`,
          kind: "harness_tweak",
          title: "Enable independent subagent review for P1 tasks",
          rationale: "Reduces rework cycles without slowing solo owner_pool dispatch.",
        },
      ],
    };
    this.state.insights.unshift(report);
    return { skipped: false, meaningful_events: 4, report };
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
