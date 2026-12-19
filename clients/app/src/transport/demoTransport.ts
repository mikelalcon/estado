// Interactive in-memory Demo Transport for offline UI inspection & preview.

import {
  buildDemoOverview,
  createInitialDemoState,
  DEMO_AUTH,
  type DemoState,
} from "../lib/demoData";
import {
  buildDefaultHarnessPresets,
  defaultTaskScope,
} from "../lib/harnessBuilder";
import {
  DEFAULT_QUESTION_PRIORITY,
  isBlockingQuestion,
} from "../lib/questionUrgency";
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
  ArtifactRevision,
  AuthMeResponse,
  AuthProvidersResponse,
  CalmInboxResponse,
  CodeMode,
  CompiledHarness,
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
  HarnessRule,
  ImportV1Options,
  InboundTrustPolicy,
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
  StoredPolicyLayer,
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
  type ClientCapabilities,
  type ConnectionState,
  type EstadoTransport,
  type ServerProfile,
  type StreamEvent,
} from "./types";

function unquoteYaml(raw: string): string {
  const s = raw.trim();
  if (s.startsWith('"') && s.endsWith('"')) {
    try {
      return JSON.parse(s) as string;
    } catch {
      return s.slice(1, -1);
    }
  }
  if (s.startsWith("'") && s.endsWith("'")) {
    return s.slice(1, -1);
  }
  return s;
}

function parseDemoHarnessYaml(yaml: string, layer: PolicyLayer): CompiledHarness {
  let version = 1;
  let autoComplete = true;
  let maxRetries = 3;
  const rules: HarnessRule[] = [];
  const lines = yaml.split(/\r?\n/);

  let cur: {
    id: string;
    name: string;
    path_globs: string[];
    min_priority: number | null;
    kind: string;
    commands: string[];
    require_github_ci: boolean;
    independence: "distinct_session" | "distinct_tool" | "distinct_owner";
    require_subagent_ro: boolean;
    specialists: string[];
    spawn_fix_subtasks: boolean;
    min_approvals: number;
    require_project_admin: boolean;
    trigger:
      | "manual"
      | "auto_after_ci"
      | "auto_after_peer_review"
      | "human_approval_then_auto_merge";
    require_small_pr: boolean;
    required: boolean;
    locked: boolean;
  } | null = null;
  let activeList: "path_globs" | "commands" | "specialists" | null = null;

  const flushCur = () => {
    if (!cur) return;
    let gate: HarnessRule["gate"];
    switch (cur.kind) {
      case "independent_review":
        gate = {
          kind: "independent_review",
          independence: cur.independence,
          require_subagent_ro: cur.require_subagent_ro,
        };
        break;
      case "specialist_pipeline":
        gate = {
          kind: "specialist_pipeline",
          specialists: cur.specialists,
          spawn_fix_subtasks: cur.spawn_fix_subtasks,
        };
        break;
      case "human_approval":
        gate = {
          kind: "human_approval",
          min_approvals: cur.min_approvals,
          require_project_admin: cur.require_project_admin,
        };
        break;
      case "pr_merge":
        gate = {
          kind: "pr_merge",
          trigger: cur.trigger,
          require_small_pr: cur.require_small_pr,
        };
        break;
      default:
        gate = {
          kind: "deterministic_check",
          commands: cur.commands,
          require_github_ci: cur.require_github_ci,
        };
    }
    rules.push({
      id: cur.id,
      name: cur.name || cur.id,
      scope: defaultTaskScope({
        path_globs: cur.path_globs,
        min_priority: cur.min_priority,
      }),
      gate,
      required: cur.required,
      locked: cur.locked,
    });
    cur = null;
    activeList = null;
  };

  for (const rawLine of lines) {
    const line = rawLine.trimEnd();
    const trimmed = line.trim();
    if (!trimmed || trimmed.startsWith("#")) continue;

    if (!line.startsWith(" ")) {
      flushCur();
      if (trimmed.startsWith("version:")) {
        version = Number(trimmed.slice(8).trim()) || 1;
      } else if (trimmed.startsWith("auto_complete_on_pass:")) {
        autoComplete = trimmed.slice(22).trim() !== "false";
      } else if (trimmed.startsWith("max_gate_retries:")) {
        maxRetries = Number(trimmed.slice(17).trim()) || 3;
      }
      continue;
    }

    if (trimmed.startsWith("- id:")) {
      flushCur();
      cur = {
        id: unquoteYaml(trimmed.slice(5)),
        name: "",
        path_globs: [],
        min_priority: null,
        kind: "deterministic_check",
        commands: [],
        require_github_ci: false,
        independence: "distinct_session",
        require_subagent_ro: false,
        specialists: [],
        spawn_fix_subtasks: true,
        min_approvals: 1,
        require_project_admin: false,
        trigger: "manual",
        require_small_pr: true,
        required: true,
        locked: false,
      };
      continue;
    }

    if (!cur) continue;

    if (trimmed.startsWith("- ") && activeList) {
      const val = unquoteYaml(trimmed.slice(2));
      if (activeList === "path_globs") cur.path_globs.push(val);
      if (activeList === "commands") cur.commands.push(val);
      if (activeList === "specialists") cur.specialists.push(val);
      continue;
    }

    activeList = null;
    const colonIdx = trimmed.indexOf(":");
    if (colonIdx === -1) continue;
    const key = trimmed.slice(0, colonIdx).trim();
    const valRaw = trimmed.slice(colonIdx + 1).trim();

    if (key === "name") cur.name = unquoteYaml(valRaw);
    else if (key === "min_priority" && valRaw && valRaw !== "null") {
      const n = Number(valRaw);
      if (Number.isFinite(n)) cur.min_priority = n;
    } else if (key === "kind") cur.kind = unquoteYaml(valRaw);
    else if (key === "require_github_ci") cur.require_github_ci = valRaw === "true";
    else if (key === "independence") {
      const v = unquoteYaml(valRaw);
      if (
        v === "distinct_session" ||
        v === "distinct_tool" ||
        v === "distinct_owner"
      ) {
        cur.independence = v;
      }
    } else if (key === "require_subagent_ro") {
      cur.require_subagent_ro = valRaw === "true";
    } else if (key === "spawn_fix_subtasks") {
      cur.spawn_fix_subtasks = valRaw !== "false";
    } else if (key === "min_approvals") {
      cur.min_approvals = Number(valRaw) || 1;
    } else if (key === "require_project_admin") {
      cur.require_project_admin = valRaw === "true";
    } else if (key === "trigger") {
      const v = unquoteYaml(valRaw);
      if (
        v === "manual" ||
        v === "auto_after_ci" ||
        v === "auto_after_peer_review" ||
        v === "human_approval_then_auto_merge"
      ) {
        cur.trigger = v;
      }
    } else if (key === "require_small_pr") {
      cur.require_small_pr = valRaw !== "false";
    } else if (key === "required") cur.required = valRaw !== "false";
    else if (key === "locked") cur.locked = valRaw === "true";
    else if (key === "path_globs" || key === "commands" || key === "specialists") {
      if (valRaw.startsWith("[") && valRaw.endsWith("]")) {
        const inner = valRaw.slice(1, -1).trim();
        const items = inner
          ? inner.split(",").map((s) => unquoteYaml(s)).filter(Boolean)
          : [];
        if (key === "path_globs") cur.path_globs = items;
        if (key === "commands") cur.commands = items;
        if (key === "specialists") cur.specialists = items;
      } else {
        activeList = key;
      }
    }
  }
  flushCur();

  return {
    version,
    auto_complete_on_pass: autoComplete,
    max_gate_retries: maxRetries,
    rules,
    locked_rule_ids: rules.filter((r) => r.locked).map((r) => r.id),
    locked_max_gate_retries: null,
    applied_layers: [layer],
  };
}

export class DemoTransport implements EstadoTransport {
  readonly capabilities: ClientCapabilities;
  readonly isDemo = true;

  private state: DemoState = createInitialDemoState();
  private demoArtifacts: Artifact[] = [
    {
      id: "art_demo_1",
      project_id: "prj_estado_v2",
      num: 1,
      code: "A1",
      kind: "plan",
      status: "in_review",
      title: "Worktree Manager Crash-Recovery Implementation Plan",
      summary: "Design for isolated git worktree creation, dirty-state snapshots, and safe cleanup on SIGTERM.",
      content_md: `# Worktree Manager Crash-Recovery Plan\n\nLinked to task **#102** and review **A2**.\n\n## Architecture\n\n\`\`\`mermaid\nflowchart LR\n  Claim[Claim Task #102] --> Create[Create Worktree]\n  Create --> Work[Agent Run]\n  Work -->|Clean exit| Verify[Run Harness Gates]\n  Work -->|Crash / SIGTERM| Snapshot[Stash Dirty Snapshot]\n  Snapshot --> Resume[Next Lease Resumes]\n\`\`\`\n\n## Key Steps\n\n1. Allocate \`~/.estado/worktrees/<project>/<slug>\` deterministically.\n2. Record active worktree path in \`task_leases\` before spawning the runner.\n3. Trap \`SIGTERM\` / \`SIGINT\` and persist uncommitted diffs to an artifact snapshot.\n4. See open billing question Q12 for shared-pool guardrails.\n`,
      mime_type: "text/markdown",
      repo_path: "crates/estado-runner/src/worktree.rs",
      external_url: null,
      entity_kind: "task",
      entity_id: "t_102",
      commit_sha: "c88b21e",
      version: 2,
      supersedes_artifact_id: null,
      created_by: "pr_agy_owl",
      updated_by: "pr_agy_owl",
      created_by_handle: "maya/agy-owl",
      updated_by_handle: "maya/agy-owl",
      created_at_ms: Date.now() - 4 * 3_600_000,
      updated_at_ms: Date.now() - 20 * 60_000,
      deleted_at_ms: null,
    },
    {
      id: "art_demo_2",
      project_id: "prj_estado_v2",
      num: 2,
      code: "A2",
      kind: "review",
      status: "approved",
      title: "Independent Code Review: Worktree Dirty-State Guard",
      summary: "Verified atomic rename lockfile, path traversal protection, and zero orphaned worktrees under stress tests.",
      content_md: `# Independent Review — Task #102\n\nReviewed plan A1 against commit \`c88b21e\`.\n\n## Findings\n\n- **Pass**: Slug sanitization rejects \`..\` and symlink escapes.\n- **Pass**: Dirty-state recovery preserves untracked files via \`git stash create --include-untracked\`.\n- **Note**: Added regression test for concurrent cleanup races.\n\n> Verdict: Ready for human sign-off once verification A3 is checked.\n`,
      mime_type: "text/markdown",
      repo_path: "crates/estado-runner/src/worktree.rs",
      external_url: "https://github.com/example/demo-app/pull/44",
      entity_kind: "task",
      entity_id: "t_102",
      commit_sha: "c88b21e",
      version: 1,
      supersedes_artifact_id: null,
      created_by: "pr_codex_fox",
      updated_by: "pr_codex_fox",
      created_by_handle: "maya/codex-fox",
      updated_by_handle: "maya/codex-fox",
      created_at_ms: Date.now() - 2 * 3_600_000,
      updated_at_ms: Date.now() - 90 * 60_000,
      deleted_at_ms: null,
    },
    {
      id: "art_demo_3",
      project_id: "prj_estado_v2",
      num: 3,
      code: "A3",
      kind: "verification",
      status: "approved",
      title: "Deterministic Harness Verification: Worktree Suite",
      summary: "All 42 cargo unit & integration tests passed with zero warnings on clean and dirty crash paths.",
      content_md: `# Verification Evidence — Task #102\n\n\`\`\`bash\ncargo test -p estado-runner worktree\n# test result: ok. 42 passed; 0 failed; 0 ignored\n\`\`\`\n\n- Clean worktree creation & teardown: **PASS**\n- SIGTERM dirty-tree preservation: **PASS**\n- Re-attach after crash: **PASS**\n`,
      mime_type: "text/markdown",
      repo_path: null,
      external_url: null,
      entity_kind: "task",
      entity_id: "t_102",
      commit_sha: "c88b21e",
      version: 1,
      supersedes_artifact_id: null,
      created_by: "pr_agy_owl",
      updated_by: "pr_agy_owl",
      created_by_handle: "maya/agy-owl",
      updated_by_handle: "maya/agy-owl",
      created_at_ms: Date.now() - 55 * 60_000,
      updated_at_ms: Date.now() - 55 * 60_000,
      deleted_at_ms: null,
    },
    {
      id: "art_demo_4",
      project_id: "prj_estado_v2",
      num: 4,
      code: "A4",
      kind: "spec",
      status: "in_review",
      title: "Shared-Pool API Billing Guardrail Spec",
      summary: "Requires explicit --ack-api-billing opt-in and hard per-session token ceilings before shared_pool dispatch.",
      content_md: `# Shared-Pool Billing Guardrail Specification\n\nAddresses task **#101** and tracks decision dependency on Q12.\n\n## Requirements\n\n- Refuse \`shared_pool\` launch unless \`ANTHROPIC_API_KEY\` is explicitly paired with \`--ack-api-billing\`.\n- Emit structured telemetry warning when session quota drops below 15%.\n- Flush Context Capsule before terminating on timeout.\n`,
      mime_type: "text/markdown",
      repo_path: "docs/specs/billing-guardrail.md",
      external_url: null,
      entity_kind: "task",
      entity_id: "t_101",
      commit_sha: "a4f91c2",
      version: 1,
      supersedes_artifact_id: null,
      created_by: "pr_codex_fox",
      updated_by: "pr_codex_fox",
      created_by_handle: "maya/codex-fox",
      updated_by_handle: "maya/codex-fox",
      created_at_ms: Date.now() - 35 * 60_000,
      updated_at_ms: Date.now() - 12 * 60_000,
      deleted_at_ms: null,
    },
    {
      id: "art_demo_5",
      project_id: "prj_estado_v2",
      num: 5,
      code: "A5",
      kind: "report",
      status: "draft",
      title: "Nightly SQLite WAL Snapshot Benchmark Report",
      summary: "VACUUM INTO completes in 18ms at 250k events without blocking concurrent SSE readers.",
      content_md: `# SQLite WAL Snapshot Benchmark\n\nPreliminary findings for Epic E1.\n\n- **Dataset**: 250,000 events, 4,200 tasks\n- **p50 snapshot time**: 18ms\n- **Reader stall**: 0ms (WAL mode)\n`,
      mime_type: "text/markdown",
      repo_path: null,
      external_url: null,
      entity_kind: "epic",
      entity_id: "ep_1",
      commit_sha: null,
      version: 1,
      supersedes_artifact_id: null,
      created_by: DEMO_AUTH.principal.id,
      updated_by: DEMO_AUTH.principal.id,
      created_by_handle: DEMO_AUTH.principal.handle,
      updated_by_handle: DEMO_AUTH.principal.handle,
      created_at_ms: Date.now() - 6 * 3_600_000,
      updated_at_ms: Date.now() - 6 * 3_600_000,
      deleted_at_ms: null,
    },
  ];
  private demoArtifactRevisions: Record<string, ArtifactRevision[]> = {
    art_demo_1: [
      {
        id: "arev_demo_1_v1",
        artifact_id: "art_demo_1",
        project_id: "prj_estado_v2",
        version: 1,
        status: "draft",
        title: "Worktree Manager Crash-Recovery Implementation Plan",
        summary: "Initial draft for worktree allocation and cleanup.",
        content_md: `# Worktree Manager Crash-Recovery Plan (v1)\n\nInitial draft covering worktree creation under \`~/.estado/worktrees/\`.\n\n- Allocate isolated directory per task lease.\n- Clean up on normal exit.\n`,
        commit_sha: "b21a09f",
        edited_by: "pr_agy_owl",
        created_at_ms: Date.now() - 4 * 3_600_000,
      },
      {
        id: "arev_demo_1_v2",
        artifact_id: "art_demo_1",
        project_id: "prj_estado_v2",
        version: 2,
        status: "in_review",
        title: "Worktree Manager Crash-Recovery Implementation Plan",
        summary: "Design for isolated git worktree creation, dirty-state snapshots, and safe cleanup on SIGTERM.",
        content_md: `# Worktree Manager Crash-Recovery Plan\n\nLinked to task **#102** and review **A2**.\n\n## Architecture\n\n\`\`\`mermaid\nflowchart LR\n  Claim[Claim Task #102] --> Create[Create Worktree]\n  Create --> Work[Agent Run]\n  Work -->|Clean exit| Verify[Run Harness Gates]\n  Work -->|Crash / SIGTERM| Snapshot[Stash Dirty Snapshot]\n  Snapshot --> Resume[Next Lease Resumes]\n\`\`\`\n\n## Key Steps\n\n1. Allocate \`~/.estado/worktrees/<project>/<slug>\` deterministically.\n2. Record active worktree path in \`task_leases\` before spawning the runner.\n3. Trap \`SIGTERM\` / \`SIGINT\` and persist uncommitted diffs to an artifact snapshot.\n4. See open billing question Q12 for shared-pool guardrails.\n`,
        commit_sha: "c88b21e",
        edited_by: "pr_agy_owl",
        created_at_ms: Date.now() - 20 * 60_000,
      },
    ],
  };
  private demoDecisions: Decision[] = [
    {
      id: "dec_demo_1",
      project_id: "prj_demo_estado",
      num: 1,
      question_id: null,
      task_id: null,
      epic_id: "ep_demo_1",
      title: "Use unified HTTP + SSE protocol for local & remote Estado",
      body: "All CLI verbs, Web PWA, and Mobile clients speak the same `/v1/projects/{id}/*` HTTP/SSE contract so local solo mode and team servers share 100% of logic.",
      alternatives: [
        "Direct SQLite access from CLI: breaks remote collaboration and multi-agent leases",
        "gRPC transport: adds browser proxy overhead for Web PWA",
      ],
      status: "accepted",
      superseded_by_decision_id: null,
      decided_by: DEMO_AUTH.principal.id,
      version: 1,
      created_at_ms: Date.now() - 86_400_000,
      updated_at_ms: Date.now() - 86_400_000,
    },
    {
      id: "dec_demo_2",
      project_id: "prj_demo_estado",
      num: 2,
      question_id: null,
      task_id: null,
      epic_id: "ep_demo_2",
      title: "Pure-React Markdown AST renderer without dangerouslySetInnerHTML",
      body: "Render chat, task descriptions, capsules, and decision records with a pure-React parser strictly allowing `http:` and `https:` links.",
      alternatives: [
        "DOMPurify + marked: heavier bundle and raw HTML surface",
      ],
      status: "accepted",
      superseded_by_decision_id: null,
      decided_by: DEMO_AUTH.principal.id,
      version: 1,
      created_at_ms: Date.now() - 3_600_000,
      updated_at_ms: Date.now() - 3_600_000,
    },
  ];
  private demoEvents: EventEnvelope[] = [
    {
      id: "ev_demo_1",
      project_id: "prj_demo_estado",
      seq: 1,
      kind: "project.created",
      entity_kind: "project",
      entity_id: "prj_demo_estado",
      actor_principal_id: DEMO_AUTH.principal.id,
      actor_handle: DEMO_AUTH.principal.handle,
      owner_principal_id: DEMO_AUTH.principal.id,
      credential_id: null,
      origin_connector_id: null,
      payload: { name: "Estado v2", slug: "estado" },
      created_at_ms: Date.now() - 172_800_000,
    },
    {
      id: "ev_demo_2",
      project_id: "prj_demo_estado",
      seq: 2,
      kind: "decision.created",
      entity_kind: "decision",
      entity_id: "dec_demo_1",
      actor_principal_id: DEMO_AUTH.principal.id,
      actor_handle: DEMO_AUTH.principal.handle,
      owner_principal_id: DEMO_AUTH.principal.id,
      credential_id: null,
      origin_connector_id: null,
      payload: {
        code: "D1",
        title: "Use unified HTTP + SSE protocol for local & remote Estado",
      },
      created_at_ms: Date.now() - 86_400_000,
    },
    {
      id: "ev_demo_3",
      project_id: "prj_demo_estado",
      seq: 3,
      kind: "task.transitioned",
      entity_kind: "task",
      entity_id: "tsk_demo_2",
      actor_principal_id: "pr_demo_claude",
      actor_handle: "maya/claude-1",
      owner_principal_id: DEMO_AUTH.principal.id,
      credential_id: null,
      origin_connector_id: null,
      payload: { code: "2", status: "in_progress", title: "Ship Calm Inbox UI" },
      created_at_ms: Date.now() - 1_800_000,
    },
  ];
  private listeners = new Set<() => void>();
  private servers: ServerProfile[] = [
    {
      id: "srv_demo_local",
      name: "local-macbook.estado",
      baseUrl: "http://127.0.0.1:8787",
      token: "demo_token_local",
      principalHandle: "alex",
      lastConnectedMs: Date.now(),
    },
    {
      id: "srv_demo_team",
      name: "team-staging.estado.dev",
      baseUrl: "https://team-staging.estado.dev",
      token: "demo_token_team",
      principalHandle: "alex",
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
      id: "cred_demo_spawner",
      principal_id: DEMO_AUTH.principal.id,
      owner_principal_id: DEMO_AUTH.principal.id,
      kind: "agent_spawner",
      token_prefix: "est_e_mac01a",
      name: "macbook-pro.local",
      scopes: ["project:read", "agent:enroll"],
      project_id: null,
      session_id: null,
      parent_session_id: null,
      parent_credential_id: null,
      policy_json: {
        allowed_roles: ["worker", "reviewer", "coordinator", "generalist"],
        allowed_pools: ["owner_pool", "manual"],
        max_session_ttl_secs: 43_200,
        max_active_sessions: 10,
      },
      sliding_ttl_secs: 30 * 86_400,
      idle_expires_at_ms: Date.now() + 30 * 86_400_000,
      absolute_expires_at_ms: Date.now() + 90 * 86_400_000,
      last_used_at_ms: Date.now() - 90_000,
      revoked_at_ms: null,
      revoked_by: null,
      created_at_ms: Date.now() - 72 * 3_600_000,
    },
    {
      id: "cred_demo_owl",
      principal_id: "pr_agy_owl",
      owner_principal_id: DEMO_AUTH.principal.id,
      kind: "agent_session",
      token_prefix: "est_a_owl92a",
      name: "agent_session:alex/agy-owl",
      scopes: ["project:read", "agent:work"],
      project_id: "prj_estado_v2",
      session_id: "sess_owl_01",
      parent_session_id: null,
      parent_credential_id: "cred_demo_spawner",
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
  private demoPresets: HarnessPresetInfo[] = buildDefaultHarnessPresets(["cargo test"]);
  private compiledHarnessByProject: Record<string, CompiledHarness> = {};
  private v1ImportedProjects = new Set<string>();
  private externalIdentities: ExternalIdentity[] = [
    {
      id: "ext_id_demo_gh",
      principal_id: DEMO_AUTH.principal.id,
      provider: "github",
      external_user_id: "10482910",
      external_handle: "alex-dev",
      email: "alex@example.com",
      verified: true,
      linked_at_ms: Date.now() - 3 * 86_400_000,
    },
  ];
  private syncConnectors: ProjectConnector[] = [
    {
      id: "conn_demo_gh",
      project_id: "prj_estado_v2",
      provider: "github",
      name: "Primary GitHub Repo",
      config_json: { repo: "acme/estado-v2" },
      has_secret: true,
      inbound_trust_policy: "project_members_only",
      enabled: true,
      created_at_ms: Date.now() - 5 * 86_400_000,
      updated_at_ms: Date.now() - 2 * 3_600_000,
    },
  ];
  private quarantineItems: QuarantineItem[] = [
    {
      id: "quar_demo_1",
      connector_id: "conn_demo_gh",
      project_id: "prj_estado_v2",
      external_id: "gh_comment_98124",
      external_url: "https://github.com/acme/estado-v2/issues/42#issuecomment-98124",
      external_author_id: "9920411",
      external_author_handle: "external-contributor",
      payload_kind: "issue_comment",
      payload_json: {
        body: "Could we also support custom webhook headers for self-hosted runners?",
      },
      reason: "Author GitHub ID 9920411 is not linked to an Estado project member",
      status: "pending",
      decided_by: null,
      decided_at_ms: null,
      created_at_ms: Date.now() - 45 * 60_000,
    },
  ];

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
      principalHandle: "alex",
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

  async getDeviceCodeInfo(userCode: string): Promise<DeviceCodeInfo> {
    const normalized = userCode.trim().toUpperCase();
    const isStepUp = normalized.startsWith("STEP");
    return {
      user_code: normalized || "DEMO-42AB",
      client_name: "workstation.local (estado-v2 CLI)",
      grant_kind: isStepUp ? "human_step_up" : "agent_spawner",
      action_hint: isStepUp
        ? "pause project estado-v2 (emergency brake)"
        : null,
      policy: isStepUp
        ? null
        : {
            allowed_roles: ["worker", "reviewer", "coordinator", "generalist"],
            allowed_pools: ["owner_pool", "manual"],
            max_session_ttl_secs: 43_200,
            max_active_sessions: 10,
          },
      status: "pending",
      expires_at_ms: Date.now() + 5 * 60_000,
    };
  }

  async approveDeviceCode(input: {
    user_code: string;
    approve: boolean;
    policy?: SpawnerPolicy;
  }): Promise<{ status: string; user_code: string }> {
    return {
      status: input.approve ? "approved" : "denied",
      user_code: input.user_code,
    };
  }

  async listProjects(): Promise<Project[]> {
    return this.state.projects.map((p) => {
      const active = this.state.tasks.filter(
        (t) =>
          t.project_id === p.id &&
          t.deleted_at_ms === null &&
          t.status !== "cancelled",
      );
      const parents = new Set(
        active.map((t) => t.parent_task_id).filter(Boolean),
      );
      const leaves = active.filter(
        (t) => t.parent_task_id !== null || !parents.has(t.id),
      );
      const done_tasks = leaves.filter((t) => t.status === "done").length;
      const open_questions = this.state.questions.filter(
        (q) => q.project_id === p.id && q.state === "open",
      ).length;
      return {
        ...p,
        done_tasks,
        total_tasks: leaves.length,
        open_questions,
      };
    });
  }

  async inspectFolder(path: string): Promise<FolderInspectResponse> {
    const trimmed = path.trim();
    const resolved = trimmed.startsWith("~")
      ? trimmed.replace(/^~/, "/home/alex")
      : trimmed;
    const normalized = resolved.replace(/\/+$/, "");
    const seg = normalized.split("/").filter(Boolean).pop() || "my-project";
    const missing =
      !normalized ||
      normalized.toLowerCase().includes("nonexistent") ||
      normalized.toLowerCase().includes("missing");

    const suggestedSlug = seg
      .toLowerCase()
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 48);
    const suggestedName = seg
      .split(/[-_]+/)
      .filter(Boolean)
      .map((s) => s.charAt(0).toUpperCase() + s.slice(1))
      .join(" ");

    const lower = normalized.toLowerCase();
    const detected_commands = missing
      ? []
      : lower.includes("web") ||
          lower.includes("app") ||
          lower.includes("node") ||
          lower.includes("ts")
        ? ["npm test"]
        : lower.includes("py") || lower.includes("python")
          ? ["pytest"]
          : lower.includes("go")
            ? ["go test ./..."]
            : ["cargo test"];

    const hasV1Log = !missing && lower.includes("estado");
    return {
      resolved_path: normalized || trimmed,
      exists: !missing,
      is_dir: !missing,
      is_git_repo: !missing,
      has_v1_log: hasV1Log,
      v1_preview: hasV1Log
        ? {
            tasks_total: 12,
            tasks_open: 4,
            subtasks_total: 6,
            questions_total: 3,
            questions_open: 1,
            decisions_total: 5,
          }
        : null,
      suggested_name: suggestedName || "New Project",
      suggested_slug: suggestedSlug || "new-project",
      detected_commands,
    };
  }

  async createProject(input: {
    slug: string;
    name: string;
    description?: string;
    root_path?: string | null;
    code_mode?: CodeMode;
    inbound_trust_policy?: InboundTrustPolicy;
    import_v1_log?: boolean;
  }): Promise<Project> {
    const now = Date.now();
    const proj: Project = {
      id: `prj_${now}`,
      slug: input.slug,
      name: input.name,
      description: input.description ?? "",
      root_path: input.root_path ?? null,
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
    if (input.import_v1_log && proj.root_path) {
      await this.importV1Log(proj.id, {
        include_done_tasks: true,
        include_resolved_questions: true,
        include_decisions: true,
      });
    }
    return { ...proj };
  }

  async importV1Log(
    projectId: string,
    opts?: ImportV1Options,
  ): Promise<V1ImportSummary> {
    const proj = this.state.projects.find((p) => p.id === projectId);
    if (!proj) throw new ApiHttpError(404, "Project not found");
    if (!proj.root_path) {
      throw new ApiHttpError(
        400,
        "Project has no local folder configured (root_path is empty).",
      );
    }
    const sourcePath = `${proj.root_path.replace(/\/+$/, "")}/.estado/log`;
    if (this.v1ImportedProjects.has(projectId)) {
      return {
        tasks_imported: 0,
        subtasks_imported: 0,
        questions_imported: 0,
        decisions_imported: 0,
        skipped_existing: 8,
        source_path: sourcePath,
      };
    }
    this.v1ImportedProjects.add(projectId);
    const includeDone = opts?.include_done_tasks !== false;
    const includeDecisions = opts?.include_decisions !== false;
    const t1 = await this.createTask(projectId, {
      title: "[v1] Imported open task from .estado/log",
      priority: 1,
      size: "M",
      description: `Imported read-only from ${sourcePath}.`,
    });
    await this.createSubtask(projectId, t1.id, {
      title: "Verify v1 subtask migration",
      priority: 2,
      size: "S",
    });
    if (includeDone) {
      const t2 = await this.createTask(projectId, {
        title: "[v1] Previously completed milestone task",
        priority: 2,
        size: "S",
        description: `Imported completed task from ${sourcePath}.`,
      });
      await this.completeTask(projectId, t2.id, true);
    }
    await this.askQuestion(projectId, {
      title: "[v1] Confirm v2 migration rollout checklist",
      why: "Imported open question from v1 .estado/log",
      priority: 2,
    });
    return {
      tasks_imported: includeDone ? 2 : 1,
      subtasks_imported: 1,
      questions_imported: 1,
      decisions_imported: includeDecisions ? 2 : 0,
      skipped_existing: 0,
      source_path: sourcePath,
    };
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
    for (const art of this.demoArtifacts) {
      if (art.deleted_at_ms !== null) continue;
      if (
        art.code.toLowerCase().includes(q) ||
        art.title.toLowerCase().includes(q) ||
        art.summary.toLowerCase().includes(q) ||
        art.content_md.toLowerCase().includes(q)
      ) {
        hits.push({
          entity_kind: "artifact",
          entity_id: art.id,
          code: art.code,
          title: art.title,
          snippet: art.summary || art.kind,
          rank: 2.5,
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
      Pick<
        Task,
        "title" | "description" | "epic_id" | "priority" | "size" | "pct" | "status_msg"
      >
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

  async deleteProject(projectId: string): Promise<void> {
    const idx = this.state.projects.findIndex((p) => p.id === projectId);
    if (idx === -1) throw new ApiHttpError(404, "Project not found");
    this.state.projects.splice(idx, 1);
    this.state.tasks = this.state.tasks.filter((t) => t.project_id !== projectId);
    this.state.epics = this.state.epics.filter((e) => e.project_id !== projectId);
    this.state.milestones = this.state.milestones.filter((m) => m.project_id !== projectId);
    this.state.questions = this.state.questions.filter((q) => q.project_id !== projectId);
    this.demoDecisions = this.demoDecisions.filter((d) => d.project_id !== projectId);
    this.demoEvents = this.demoEvents.filter((ev) => ev.project_id !== projectId);
  }

  async listEvents(
    projectId: string,
    opts?: { sinceSeq?: number; limit?: number; order?: "desc" | "asc" },
  ): Promise<EventEnvelope[]> {
    const sinceSeq = opts?.sinceSeq ?? 0;
    const limit = opts?.limit ?? 50;
    const order = opts?.order ?? (sinceSeq <= 0 ? "desc" : "asc");
    const filtered = this.demoEvents.filter(
      (ev) => ev.project_id === projectId && ev.seq > sinceSeq,
    );
    const sorted = [...filtered].sort((a, b) =>
      order === "desc" ? b.seq - a.seq : a.seq - b.seq,
    );
    return sorted.slice(0, limit).map((e) => ({ ...e }));
  }

  async listDecisions(projectId: string): Promise<Decision[]> {
    return this.demoDecisions
      .filter((d) => d.project_id === projectId)
      .sort((a, b) => b.num - a.num)
      .map((d) => ({ ...d, alternatives: [...d.alternatives] }));
  }

  async createDecision(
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
    const nextNum =
      this.demoDecisions
        .filter((d) => d.project_id === projectId)
        .reduce((acc, d) => Math.max(acc, d.num), 0) + 1;
    const now = Date.now();
    const dec: Decision = {
      id: `dec_${nextNum}_${now}`,
      project_id: projectId,
      num: nextNum,
      question_id: input.question_id ?? null,
      task_id: input.task_id ?? null,
      epic_id: input.epic_id ?? null,
      title: input.title,
      body: input.body ?? "",
      alternatives: input.alternatives ?? [],
      status: input.status ?? "accepted",
      superseded_by_decision_id: null,
      decided_by: DEMO_AUTH.principal.id,
      version: 1,
      created_at_ms: now,
      updated_at_ms: now,
    };
    this.demoDecisions.unshift(dec);
    const nextSeq =
      this.demoEvents.reduce((acc, e) => Math.max(acc, e.seq), 0) + 1;
    this.demoEvents.push({
      id: `ev_${nextSeq}_${now}`,
      project_id: projectId,
      seq: nextSeq,
      kind: "decision.created",
      entity_kind: "decision",
      entity_id: dec.id,
      actor_principal_id: DEMO_AUTH.principal.id,
      actor_handle: DEMO_AUTH.principal.handle,
      owner_principal_id: DEMO_AUTH.principal.id,
      credential_id: null,
      origin_connector_id: null,
      payload: { code: `D${dec.num}`, title: dec.title },
      created_at_ms: now,
    });
    return { ...dec, alternatives: [...dec.alternatives] };
  }

  async supersedeDecision(
    projectId: string,
    decisionId: string,
    newDecisionId: string,
  ): Promise<Decision> {
    const target = this.demoDecisions.find(
      (d) => d.project_id === projectId && d.id === decisionId,
    );
    if (!target) throw new ApiHttpError(404, "Decision not found");
    target.status = "superseded";
    target.superseded_by_decision_id = newDecisionId;
    target.version += 1;
    target.updated_at_ms = Date.now();
    return { ...target, alternatives: [...target.alternatives] };
  }

  // --- Artifacts (A#) ---

  private resolveDemoArtifact(projectId: string, artifactRef: string): Artifact {
    const trimmed = artifactRef.trim();
    const upper = trimmed.toUpperCase();
    const numMatch = upper.match(/^A?(\d+)$/);
    const found = this.demoArtifacts.find(
      (a) =>
        a.project_id === projectId &&
        a.deleted_at_ms === null &&
        (a.id === trimmed ||
          a.code.toUpperCase() === upper ||
          (numMatch !== null && a.num === Number.parseInt(numMatch[1], 10))),
    );
    if (!found) {
      throw new ApiHttpError(404, `Artifact ${artifactRef} not found`);
    }
    return found;
  }

  async listArtifacts(
    projectId: string,
    opts?: ListArtifactsOpts,
  ): Promise<Artifact[]> {
    let taskIdFilter: string | null = null;
    if (opts?.task) {
      const clean = opts.task.trim().replace(/^#/, "");
      const task = this.state.tasks.find(
        (t) =>
          t.project_id === projectId &&
          (t.id === clean || t.code === clean),
      );
      taskIdFilter = task?.id ?? clean;
    }
    return this.demoArtifacts
      .filter((a) => {
        if (a.project_id !== projectId) return false;
        if (!opts?.include_deleted && a.deleted_at_ms !== null) return false;
        if (opts?.kind && a.kind !== opts.kind) return false;
        if (opts?.status && a.status !== opts.status) return false;
        if (taskIdFilter) {
          return a.entity_kind === "task" && a.entity_id === taskIdFilter;
        }
        if (opts?.entity_kind && a.entity_kind !== opts.entity_kind) return false;
        if (opts?.entity_id && a.entity_id !== opts.entity_id) return false;
        return true;
      })
      .sort((a, b) => b.updated_at_ms - a.updated_at_ms)
      .map((a) => ({ ...a }));
  }

  async getArtifact(
    projectId: string,
    artifactRef: string,
  ): Promise<ArtifactDetail> {
    const art = this.resolveDemoArtifact(projectId, artifactRef);
    const approvals = this.state.approvals
      .filter((ap) => ap.entity_kind === "artifact" && ap.entity_id === art.id)
      .map((ap) => ({ ...ap }));
    const revisions = (
      this.demoArtifactRevisions[art.id] ?? [
        {
          id: `arev_${art.id}_v${art.version}`,
          artifact_id: art.id,
          project_id: art.project_id,
          version: art.version,
          status: art.status,
          title: art.title,
          summary: art.summary,
          content_md: art.content_md,
          commit_sha: art.commit_sha,
          edited_by: art.updated_by,
          created_at_ms: art.updated_at_ms,
        },
      ]
    ).map((r) => ({ ...r }));
    return {
      ...art,
      approvals,
      revisions,
    };
  }

  async createArtifact(
    projectId: string,
    input: CreateArtifactInput,
  ): Promise<Artifact> {
    const nextNum =
      this.demoArtifacts
        .filter((a) => a.project_id === projectId)
        .reduce((acc, a) => Math.max(acc, a.num), 0) + 1;
    const now = Date.now();
    let entityKind = input.entity_kind ?? null;
    let entityId = input.entity_id ?? null;
    if (input.task_code) {
      const clean = input.task_code.trim().replace(/^#/, "");
      const t = this.state.tasks.find(
        (x) => x.project_id === projectId && (x.id === clean || x.code === clean),
      );
      entityKind = "task";
      entityId = t?.id ?? clean;
    } else if (input.epic_code) {
      const clean = input.epic_code.trim().replace(/^E/i, "");
      const e = this.state.epics.find(
        (x) =>
          x.project_id === projectId &&
          (x.id === input.epic_code || String(x.num) === clean),
      );
      entityKind = "epic";
      entityId = e?.id ?? input.epic_code;
    }
    const autoSummary =
      input.summary?.trim() ||
      input.content_md
        .split("\n")
        .map((l) => l.trim().replace(/^#+\s*/, ""))
        .find((l) => l.length > 0 && !l.startsWith("```") && !l.startsWith("---"))
        ?.slice(0, 160) ||
      "";
    const art: Artifact = {
      id: `art_${nextNum}_${now}`,
      project_id: projectId,
      num: nextNum,
      code: `A${nextNum}`,
      kind: input.kind,
      status: input.status ?? "draft",
      title: input.title,
      summary: autoSummary,
      content_md: input.content_md,
      mime_type: input.mime_type ?? "text/markdown",
      repo_path: input.repo_path ?? null,
      external_url: input.external_url ?? null,
      entity_kind: entityKind,
      entity_id: entityId,
      commit_sha: input.commit_sha ?? null,
      version: 1,
      supersedes_artifact_id: input.supersedes_artifact_id ?? null,
      created_by: DEMO_AUTH.principal.id,
      updated_by: DEMO_AUTH.principal.id,
      created_by_handle: DEMO_AUTH.principal.handle,
      updated_by_handle: DEMO_AUTH.principal.handle,
      created_at_ms: now,
      updated_at_ms: now,
      deleted_at_ms: null,
    };
    this.demoArtifacts.unshift(art);
    this.demoArtifactRevisions[art.id] = [
      {
        id: `arev_${art.id}_v1`,
        artifact_id: art.id,
        project_id: projectId,
        version: 1,
        status: art.status,
        title: art.title,
        summary: art.summary,
        content_md: art.content_md,
        commit_sha: art.commit_sha,
        edited_by: DEMO_AUTH.principal.id,
        created_at_ms: now,
      },
    ];
    return { ...art };
  }

  async updateArtifact(
    projectId: string,
    artifactRef: string,
    patch: UpdateArtifactInput,
  ): Promise<Artifact> {
    const art = this.resolveDemoArtifact(projectId, artifactRef);
    const now = Date.now();
    if (patch.title !== undefined) art.title = patch.title;
    if (patch.summary !== undefined) art.summary = patch.summary;
    if (patch.content_md !== undefined) art.content_md = patch.content_md;
    if (patch.mime_type !== undefined) art.mime_type = patch.mime_type;
    if (patch.status !== undefined) art.status = patch.status;
    if (patch.repo_path !== undefined) art.repo_path = patch.repo_path;
    if (patch.external_url !== undefined) art.external_url = patch.external_url;
    if (patch.commit_sha !== undefined) art.commit_sha = patch.commit_sha;
    art.version += 1;
    art.updated_by = DEMO_AUTH.principal.id;
    art.updated_by_handle = DEMO_AUTH.principal.handle;
    art.updated_at_ms = now;
    const revs = this.demoArtifactRevisions[art.id] ?? [];
    revs.push({
      id: `arev_${art.id}_v${art.version}`,
      artifact_id: art.id,
      project_id: projectId,
      version: art.version,
      status: art.status,
      title: art.title,
      summary: art.summary,
      content_md: art.content_md,
      commit_sha: art.commit_sha,
      edited_by: DEMO_AUTH.principal.id,
      created_at_ms: now,
    });
    this.demoArtifactRevisions[art.id] = revs;
    return { ...art };
  }

  async approveArtifact(
    projectId: string,
    artifactRef: string,
    input: ApproveArtifactInput,
  ): Promise<ApproveArtifactResponse> {
    const art = this.resolveDemoArtifact(projectId, artifactRef);
    const now = Date.now();
    const approval: Approval = {
      id: `apr_art_${now}`,
      project_id: projectId,
      entity_kind: "artifact",
      entity_id: art.id,
      principal_id: DEMO_AUTH.principal.id,
      verdict: input.verdict,
      note: input.note ?? null,
      commit_sha: input.commit_sha ?? art.commit_sha,
      created_at_ms: now,
      updated_at_ms: now,
    };
    this.state.approvals.push(approval);
    art.status =
      input.verdict === "approved"
        ? "approved"
        : input.verdict === "changes_requested"
          ? "draft"
          : "archived";
    art.updated_by = DEMO_AUTH.principal.id;
    art.updated_by_handle = DEMO_AUTH.principal.handle;
    art.updated_at_ms = now;
    return {
      artifact: { ...art },
      approval: { ...approval },
    };
  }

  async deleteArtifact(projectId: string, artifactRef: string): Promise<void> {
    const art = this.resolveDemoArtifact(projectId, artifactRef);
    art.deleted_at_ms = Date.now();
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
      priority: input.priority ?? DEFAULT_QUESTION_PRIORITY,
      blocking: isBlockingQuestion({ priority: input.priority ?? DEFAULT_QUESTION_PRIORITY }),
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
    if (isBlockingQuestion(q)) {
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

  async archiveRoom(_projectId: string, roomId: string): Promise<void> {
    this.state.rooms = this.state.rooms.filter((r) => r.id !== roomId);
    this.state.threads = this.state.threads.filter((t) => t.room_id !== roomId);
  }

  async deleteThread(_projectId: string, threadId: string): Promise<void> {
    this.state.threads = this.state.threads.filter((t) => t.id !== threadId);
    delete this.state.messages[threadId];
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

  async updateAgentRole(
    _projectId: string,
    principalId: string,
    roleProfile: AgentRoleProfile,
  ): Promise<void> {
    if (roleProfile === "coordinator") {
      await this.reassignCoordinator(_projectId, principalId);
      return;
    }
    const ag = this.state.agents.find((a) => a.principal_id === principalId);
    if (!ag) return;
    ag.role_profile = roleProfile;
    ag.is_coordinator = false;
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

  async listPasskeys(): Promise<PasskeySummary[]> {
    return [];
  }

  async deletePasskey(_credentialIdB64: string): Promise<void> {}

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
    if (!cred) return { revoked: false, closed_streams: 0, revoked_children: 0 };
    const now = Date.now();
    cred.revoked_at_ms = now;
    cred.revoked_by = DEMO_AUTH.principal.id;
    let revokedChildren = 0;
    if (cred.kind === "agent_spawner") {
      for (const child of this.credentials) {
        if (child.parent_credential_id === cred.id && !child.revoked_at_ms) {
          child.revoked_at_ms = now;
          child.revoked_by = DEMO_AUTH.principal.id;
          revokedChildren += 1;
        }
      }
    }
    return {
      revoked: true,
      closed_streams: 1 + revokedChildren,
      revoked_children: revokedChildren,
    };
  }

  async listHarnessPresets(projectId?: string): Promise<HarnessPresetInfo[]> {
    const proj = projectId
      ? this.state.projects.find((p) => p.id === projectId)
      : undefined;
    const rp = (proj?.root_path ?? "").toLowerCase();
    const detected =
      rp.includes("web") || rp.includes("app") || rp.includes("node")
        ? ["npm test"]
        : rp.includes("py")
          ? ["pytest"]
          : ["cargo test"];
    this.demoPresets = buildDefaultHarnessPresets(detected);
    return this.demoPresets;
  }

  async getProjectHarness(projectId: string): Promise<ProjectHarnessResponse> {
    const layers = this.harnessLayers[projectId] ?? [];
    const fallbackPreset =
      this.demoPresets.find((p) => p.preset === "risk_tiered") ??
      this.demoPresets[0];
    const fallbackCompiled: CompiledHarness = fallbackPreset.compiled ?? {
      version: fallbackPreset.spec.version,
      auto_complete_on_pass: fallbackPreset.spec.auto_complete_on_pass,
      max_gate_retries: fallbackPreset.spec.max_gate_retries,
      rules: fallbackPreset.spec.rules,
      locked_rule_ids: [],
      locked_max_gate_retries: null,
      applied_layers: ["server_preset"],
    };
    const compiled =
      this.compiledHarnessByProject[projectId] ?? fallbackCompiled;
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
    const matchedPreset = this.demoPresets.find(
      (p) => p.yaml.trim() === yaml.trim(),
    );
    const compiled: CompiledHarness = matchedPreset
      ? {
          version: matchedPreset.spec.version,
          auto_complete_on_pass: matchedPreset.spec.auto_complete_on_pass,
          max_gate_retries: matchedPreset.spec.max_gate_retries,
          rules: matchedPreset.spec.rules,
          locked_rule_ids: [],
          locked_max_gate_retries: null,
          applied_layers: [layer],
        }
      : parseDemoHarnessYaml(yaml, layer);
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
    projectId: string,
    trigger: "manual" | "scheduled" = "manual",
  ): Promise<RunAnalystResponse> {
    const now = Date.now();
    const staleCandidate = this.state.tasks.find(
      (t) =>
        t.project_id === projectId &&
        t.status === "defined" &&
        t.deleted_at_ms === null,
    );
    const report: InsightReport = {
      id: `rep_${now}`,
      title: `On-Demand Performance Review (${trigger})`,
      summary:
        "Deterministic 8-suite performance audit completed across active tasks, review cycles, human Q# latency, and pruning candidates.",
      created_at_ms: now,
      metrics: [
        {
          label: "Open Blocking Q#",
          value: String(
            this.state.questions.filter(
              (q) => q.state === "open" && isBlockingQuestion(q),
            ).length,
          ),
          tone: "ok",
        },
        { label: "First-Pass Approval", value: "88%", tone: "ok" },
        { label: "Scope Creep", value: "+12%", tone: "ok" },
        {
          label: "Prune Candidates",
          value: staleCandidate ? "1" : "0",
          tone: staleCandidate ? "warn" : "ok",
        },
      ],
      recommendations: [
        ...(staleCandidate
          ? [
              {
                id: `rec_prune_${now}`,
                kind: "prune" as const,
                title: `Prune/cancel #${staleCandidate.code}: ${staleCandidate.title}`,
                rationale:
                  "Untouched defined task without an active lease. Cancel to keep backlog lean.",
                severity: "low",
                status: "open" as const,
                target_entity_id: staleCandidate.id,
                promoted_entity_kind: null,
                promoted_entity_id: null,
                promoted: false,
              },
            ]
          : []),
        {
          id: `rec_${now}`,
          kind: "harness_tweak",
          title: "Enable independent subagent review for P1 tasks",
          rationale:
            "Reduces rework cycles without slowing solo owner_pool dispatch.",
          severity: "medium",
          status: "open",
          target_entity_id: null,
          promoted_entity_kind: null,
          promoted_entity_id: null,
          promoted: false,
        },
      ],
    };
    this.state.insights.unshift(report);
    return { skipped: false, meaningful_events: 4, report };
  }

  async listInsights(): Promise<InsightReport[]> {
    return this.state.insights.map((rep) => ({
      ...rep,
      metrics: rep.metrics.map((m) => ({ ...m })),
      recommendations: rep.recommendations.map((r) => ({ ...r })),
    }));
  }

  async promoteInsightRecommendation(
    projectId: string,
    recId: string,
  ): Promise<PromoteInsightRecommendationResponse> {
    for (const report of this.state.insights) {
      const rec = report.recommendations.find((r) => r.id === recId);
      if (!rec) continue;
      const curStatus = rec.status ?? (rec.promoted ? "promoted" : "open");
      if (curStatus !== "open") {
        throw new ApiHttpError(
          409,
          `Recommendation ${recId} is already ${curStatus}`,
        );
      }

      let entityKind = "decision";
      let entityId = `dec_${Date.now()}`;

      if (rec.kind === "prune") {
        if (rec.target_entity_id) {
          const target = this.state.tasks.find(
            (t) => t.id === rec.target_entity_id,
          );
          if (target && target.status !== "done" && target.status !== "cancelled") {
            target.status = "cancelled";
            target.updated_at_ms = Date.now();
          }
          entityKind = "task_cancelled";
          entityId = rec.target_entity_id;
        } else {
          const title =
            rec.title.startsWith("[Prune]") || rec.title.startsWith("Prune")
              ? rec.title
              : `[Prune] ${rec.title}`;
          const created = await this.createTask(projectId, {
            title,
            description: rec.rationale,
            priority: 2,
            size: "M",
          });
          entityKind = "task";
          entityId = created.id;
        }
      } else if (rec.kind === "task") {
        const created = await this.createTask(projectId, {
          title: rec.title,
          description: rec.rationale,
          priority: 2,
          size: "M",
        });
        entityKind = "task";
        entityId = created.id;
      }

      rec.status = "promoted";
      rec.promoted = true;
      rec.promoted_entity_kind = entityKind;
      rec.promoted_entity_id = entityId;
      return {
        recommendation: { ...rec },
        promoted_entity_kind: entityKind,
        promoted_entity_id: entityId,
      };
    }
    throw new ApiHttpError(404, `Recommendation ${recId} not found`);
  }

  async dismissInsightRecommendation(
    _projectId: string,
    recId: string,
  ): Promise<{ recommendation: InsightReport["recommendations"][number] }> {
    for (const report of this.state.insights) {
      const rec = report.recommendations.find((r) => r.id === recId);
      if (!rec) continue;
      const curStatus = rec.status ?? (rec.promoted ? "promoted" : "open");
      if (curStatus === "promoted") {
        throw new ApiHttpError(
          409,
          `Recommendation ${recId} is already promoted and cannot be dismissed`,
        );
      }
      rec.status = "dismissed";
      rec.promoted = false;
      return { recommendation: { ...rec } };
    }
    throw new ApiHttpError(404, `Recommendation ${recId} not found`);
  }

  // --- Linked External Identities & External Sync / Quarantine (Demo Mode) ---

  async listMyIdentities(): Promise<ExternalIdentitiesResponse> {
    return {
      identities: this.externalIdentities.map((id) => ({ ...id })),
      gh_cli_available: true,
    };
  }

  async linkExternalIdentity(input: {
    provider: "github" | "linear";
    token?: string;
    external_user_id?: string;
    external_handle?: string;
    email?: string;
  }): Promise<ExternalIdentity> {
    const now = Date.now();
    const verified = Boolean(input.token?.trim());
    const resolvedUserId =
      input.external_user_id?.trim() ||
      (input.provider === "github"
        ? String(10000000 + (now % 8999999))
        : `lin_usr_${now.toString(36)}`);
    const resolvedHandle =
      input.external_handle?.trim() ||
      (verified
        ? input.provider === "github"
          ? "alex-dev"
          : "alex-linear"
        : null);

    const existing = this.externalIdentities.find(
      (i) =>
        i.provider === input.provider &&
        i.external_user_id === resolvedUserId,
    );
    if (existing) {
      existing.external_handle = resolvedHandle ?? existing.external_handle;
      existing.email = input.email?.trim() || existing.email;
      existing.verified = existing.verified || verified;
      existing.linked_at_ms = now;
      return { ...existing };
    }

    const created: ExternalIdentity = {
      id: `ext_id_${now}_${Math.random().toString(36).slice(2, 6)}`,
      principal_id: DEMO_AUTH.principal.id,
      provider: input.provider,
      external_user_id: resolvedUserId,
      external_handle: resolvedHandle,
      email: input.email?.trim() || null,
      verified,
      linked_at_ms: now,
    };
    this.externalIdentities.push(created);
    return { ...created };
  }

  async linkGithubViaCli(): Promise<ExternalIdentity> {
    return this.linkExternalIdentity({
      provider: "github",
      token: "gh_cli_verified",
      external_user_id: "10482910",
      external_handle: "alex-dev",
      email: "alex@example.com",
    });
  }

  async unlinkExternalIdentity(id: string): Promise<{ unlinked: boolean }> {
    const before = this.externalIdentities.length;
    this.externalIdentities = this.externalIdentities.filter((i) => i.id !== id);
    return { unlinked: this.externalIdentities.length < before };
  }

  async listSyncConnectors(projectId: string): Promise<ProjectConnector[]> {
    return this.syncConnectors
      .filter((c) => c.project_id === projectId)
      .map((c) => ({ ...c, config_json: { ...c.config_json } }));
  }

  async createSyncConnector(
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
    const now = Date.now();
    const config_json: Record<string, unknown> = {};
    if (input.repo?.trim()) config_json.repo = input.repo.trim();
    if (input.team_key?.trim()) config_json.team_key = input.team_key.trim();
    const created: ProjectConnector = {
      id: `conn_${now}_${Math.random().toString(36).slice(2, 6)}`,
      project_id: projectId,
      provider: input.provider,
      name: input.name.trim(),
      config_json,
      has_secret: Boolean(input.token?.trim()),
      inbound_trust_policy: input.inbound_trust_policy ?? "project_members_only",
      enabled: input.enabled ?? true,
      created_at_ms: now,
      updated_at_ms: now,
    };
    this.syncConnectors.push(created);
    return { ...created, config_json: { ...created.config_json } };
  }

  async updateSyncConnectorPolicy(
    projectId: string,
    connectorId: string,
    input: {
      inbound_trust_policy: InboundTrustPolicy;
      enabled: boolean;
    },
  ): Promise<ProjectConnector> {
    const conn = this.syncConnectors.find(
      (c) => c.project_id === projectId && c.id === connectorId,
    );
    if (!conn) throw new ApiHttpError(404, "Connector not found");
    conn.inbound_trust_policy = input.inbound_trust_policy;
    conn.enabled = input.enabled;
    conn.updated_at_ms = Date.now();
    return { ...conn, config_json: { ...conn.config_json } };
  }

  async deleteSyncConnector(
    projectId: string,
    connectorId: string,
  ): Promise<{ deleted: boolean }> {
    const before = this.syncConnectors.length;
    this.syncConnectors = this.syncConnectors.filter(
      (c) => !(c.project_id === projectId && c.id === connectorId),
    );
    return { deleted: this.syncConnectors.length < before };
  }

  async listSyncQuarantine(
    projectId: string,
    status?: "pending" | "promoted" | "dismissed",
  ): Promise<QuarantineItem[]> {
    return this.quarantineItems
      .filter(
        (q) =>
          q.project_id === projectId && (!status || q.status === status),
      )
      .map((q) => ({ ...q, payload_json: { ...q.payload_json } }));
  }

  async decideSyncQuarantine(
    projectId: string,
    itemId: string,
    decision: "promoted" | "dismissed",
  ): Promise<QuarantineItem> {
    const item = this.quarantineItems.find(
      (q) => q.project_id === projectId && q.id === itemId,
    );
    if (!item) throw new ApiHttpError(404, "Quarantine item not found");
    item.status = decision;
    item.decided_by = DEMO_AUTH.principal.id;
    item.decided_at_ms = Date.now();
    return { ...item, payload_json: { ...item.payload_json } };
  }

  subscribeEvents(
    _projectId: string | undefined,
    onEvent: (ev: StreamEvent) => void,
  ): () => void {
    onEvent({ type: "connected" });
    return () => {};
  }
}
