// Canonical Estado v2 TypeScript domain & API types matching `estado-core` and `estado-server`.

export type PrincipalKind = "human" | "agent";
export type ServerRole = "admin" | "user";
export type ProjectRole = "project_admin" | "member" | "viewer";
export type CodeMode = "local_git" | "github";
export type InboundTrustPolicy =
  | "project_members_only"
  | "repo_collaborators"
  | "outbound_only";

export type MilestoneStatus = "open" | "done" | "cancelled";
export type EpicStatus =
  | "defined"
  | "in_progress"
  | "in_review"
  | "stalled"
  | "done"
  | "cancelled";

export type TaskStatus =
  | "defined"
  | "in_progress"
  | "in_review"
  | "stalled"
  | "done"
  | "cancelled"
  | "failed";

export type WorkflowBucket = "in_progress" | "pending" | "done";
export type TaskSize = "XS" | "S" | "M" | "L" | "XL";

export type EntityKind =
  | "milestone"
  | "epic"
  | "task"
  | "question"
  | "decision"
  | "artifact";

export type QuestionState = "open" | "answered" | "retired";
export type DecisionStatus = "proposed" | "accepted" | "superseded" | "rejected";
export type ApprovalVerdict =
  | "pending"
  | "approved"
  | "changes_requested"
  | "rejected";

export type ThreadScopeKind = "room" | "entity";
export type ThreadStatus = "open" | "resolved" | "archived";
export type SubscriptionState = "subscribed" | "muted";

export type AgentRoleProfile =
  | "coordinator"
  | "worker"
  | "reviewer"
  | "analyst"
  | "generalist";

export type PoolMode = "manual" | "owner_pool" | "shared_pool";
export type DeliveryMode = "push" | "cron" | "runner" | "pull_only";
export type PresenceState =
  | "listening"
  | "active"
  | "awaiting_approval"
  | "pull_only"
  | "offline";

export type QuotaState = "ok" | "low" | "exhausted" | "unknown";
export type InboxTier = "blocking" | "ready_fyi" | "background";

export type SearchEntityKind =
  | "epic"
  | "task"
  | "question"
  | "decision"
  | "capsule"
  | "message"
  | "artifact";

export interface Principal {
  id: string;
  kind: PrincipalKind;
  handle: string;
  display_name: string;
  owner_principal_id: string | null;
  color: string | null;
  active: boolean;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface ProjectMembership {
  project_id: string;
  principal_id: string;
  role: ProjectRole;
  added_by: string | null;
  created_at_ms: number;
}

export interface AuthMeResponse {
  principal: Principal;
  server_role: ServerRole;
  credential_id: string;
  credential_kind: string;
  scopes: string[];
  memberships: ProjectMembership[];
}

export interface AuthProvidersResponse {
  mode: "local_solo" | "team" | string;
  bootstrap_required: boolean;
  providers: {
    local_auto: boolean;
    qr_pairing: boolean;
    device_code: boolean;
    passkey: boolean;
    github: boolean;
    google: boolean;
  };
  enabled_providers: string[];
}

export interface PasskeySummary {
  credential_id_b64: string;
  name: string;
  sign_count: number;
  created_at_ms: number;
  last_used_at_ms: number | null;
}

export interface CreatePairResponse {
  code: string;
  pair_url: string;
  qr_svg?: string;
  expires_at_ms: number;
  lan_tls_enabled?: boolean;
  public_https_enabled?: boolean;
  pairing_hint?: string | null;
}

export interface ExchangePairResponse {
  principal: Principal;
  credential: {
    id: string;
    name: string;
    token_prefix: string;
  };
  token: string;
}

export interface InvitePreviewResponse {
  id: string;
  server_role: ServerRole;
  project_id: string | null;
  project_role: ProjectRole | null;
  suggested_handle: string | null;
  expires_at_ms: number;
}

export interface V1LogPreview {
  tasks_total: number;
  tasks_open: number;
  subtasks_total: number;
  questions_total: number;
  questions_open: number;
  decisions_total: number;
}

export interface ImportV1Options {
  include_done_tasks?: boolean;
  include_resolved_questions?: boolean;
  include_decisions?: boolean;
}

export interface V1ImportSummary {
  tasks_imported: number;
  subtasks_imported: number;
  questions_imported: number;
  decisions_imported: number;
  skipped_existing: number;
  source_path: string;
}

export interface FolderInspectResponse {
  resolved_path: string;
  exists: boolean;
  is_dir: boolean;
  is_git_repo: boolean;
  has_v1_log: boolean;
  v1_preview?: V1LogPreview | null;
  suggested_name: string;
  suggested_slug: string;
  detected_commands: string[];
}

export interface Project {
  id: string;
  slug: string;
  name: string;
  description: string;
  root_path: string | null;
  git_remote?: string | null;
  code_mode: CodeMode;
  paused: boolean;
  paused_reason: string | null;
  paused_at_ms: number | null;
  patrol_interval_secs: number;
  inbound_trust_policy: InboundTrustPolicy;
  max_gate_retries: number;
  version: number;
  created_at_ms: number;
  updated_at_ms: number;
  /** Live sidebar summary counts populated by `GET /v1/projects`. */
  done_tasks?: number;
  total_tasks?: number;
  open_questions?: number;
}

export interface Milestone {
  id: string;
  project_id: string;
  num: number;
  slug: string;
  title: string;
  description: string;
  target_date: string | null;
  status: MilestoneStatus;
  sort_order: number;
  version: number;
  created_at_ms: number;
  updated_at_ms: number;
  closed_at_ms: number | null;
}

export interface Epic {
  id: string;
  project_id: string;
  num: number;
  milestone_id: string | null;
  title: string;
  outcome: string;
  description: string;
  status: EpicStatus;
  priority: number;
  sort_order: number;
  version: number;
  created_at_ms: number;
  updated_at_ms: number;
  closed_at_ms: number | null;
}

export interface Task {
  id: string;
  project_id: string;
  epic_id: string | null;
  milestone_id: string | null;
  parent_task_id: string | null;
  task_num: number;
  sub_num: number | null;
  code: string;
  title: string;
  description: string;
  status: TaskStatus;
  priority: number;
  size: TaskSize;
  area_tags: string[];
  pct: number;
  status_msg: string | null;
  stall_reason: string | null;
  stall_question_id: string | null;
  assignee_principal_id: string | null;
  created_by_principal_id: string | null;
  active_ms_accum: number;
  blocked_ms_accum: number;
  pace_drift_level: number;
  branch: string | null;
  commit_sha: string | null;
  pr_url: string | null;
  no_commit: boolean;
  review_cycle: number;
  harness_retry_count: number;
  completed_at_ms: number | null;
  deleted_at_ms: number | null;
  version: number;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface Question {
  id: string;
  project_id: string;
  num: number;
  task_id: string | null;
  epic_id: string | null;
  title: string;
  why: string;
  body: string;
  options: string[];
  state: QuestionState;
  priority: number;
  blocking: boolean;
  current_pick: string | null;
  current_pick_sure: number | null;
  current_pick_by: string | null;
  answer_summary: string | null;
  answered_by: string | null;
  retire_reason: string | null;
  asked_by: string | null;
  version: number;
  created_at_ms: number;
  updated_at_ms: number;
  resolved_at_ms: number | null;
}

export interface PickHistoryEntry {
  id: string;
  project_id: string;
  question_id: string;
  principal_id: string | null;
  pick_text: string;
  sure_pct: number;
  rationale: string | null;
  created_at_ms: number;
}

export interface Decision {
  id: string;
  project_id: string;
  num: number;
  question_id: string | null;
  task_id: string | null;
  epic_id: string | null;
  title: string;
  body: string;
  alternatives: string[];
  status: DecisionStatus;
  superseded_by_decision_id: string | null;
  decided_by: string | null;
  version: number;
  created_at_ms: number;
  updated_at_ms: number;
}

export type ArtifactKind =
  | "plan"
  | "report"
  | "spec"
  | "review"
  | "verification"
  | "diff_summary"
  | "attachment";

export type ArtifactStatus =
  | "draft"
  | "in_review"
  | "approved"
  | "superseded"
  | "archived";

export interface Artifact {
  id: string;
  project_id: string;
  num: number;
  code: string;
  kind: ArtifactKind;
  status: ArtifactStatus;
  title: string;
  summary: string;
  content_md: string;
  mime_type: string;
  repo_path: string | null;
  external_url: string | null;
  entity_kind: EntityKind | null;
  entity_id: string | null;
  commit_sha: string | null;
  version: number;
  supersedes_artifact_id: string | null;
  created_by: string | null;
  updated_by: string | null;
  created_by_handle: string | null;
  updated_by_handle: string | null;
  redacted_count?: number;
  created_at_ms: number;
  updated_at_ms: number;
  deleted_at_ms: number | null;
}

export interface ArtifactRevision {
  id: string;
  artifact_id: string;
  project_id: string;
  version: number;
  status: ArtifactStatus;
  title: string;
  summary: string;
  content_md: string;
  commit_sha: string | null;
  edited_by: string | null;
  created_at_ms: number;
}

export interface ArtifactDetail extends Artifact {
  approvals: Approval[];
  revisions: ArtifactRevision[];
}

export interface ListArtifactsOpts {
  kind?: ArtifactKind;
  status?: ArtifactStatus;
  entity_kind?: EntityKind;
  entity_id?: string;
  task?: string;
  include_deleted?: boolean;
}

export interface CreateArtifactInput {
  kind: ArtifactKind;
  status?: ArtifactStatus;
  title: string;
  summary?: string;
  content_md: string;
  mime_type?: string;
  repo_path?: string | null;
  external_url?: string | null;
  entity_kind?: EntityKind | null;
  entity_id?: string | null;
  task_code?: string | null;
  epic_code?: string | null;
  milestone_code?: string | null;
  decision_code?: string | null;
  question_code?: string | null;
  commit_sha?: string | null;
  supersedes_artifact_id?: string | null;
}

export interface UpdateArtifactInput {
  title?: string;
  summary?: string;
  content_md?: string;
  mime_type?: string;
  status?: ArtifactStatus;
  repo_path?: string | null;
  external_url?: string | null;
  commit_sha?: string | null;
  expected_version?: number;
}

export interface ApproveArtifactInput {
  verdict: "approved" | "changes_requested" | "rejected";
  note?: string;
  commit_sha?: string;
}

export interface ApproveArtifactResponse {
  artifact: Artifact;
  approval: Approval;
}

export interface EventEnvelope {
  id: string;
  project_id: string;
  seq: number;
  kind: string;
  entity_kind: string | null;
  entity_id: string | null;
  actor_principal_id: string;
  actor_handle?: string | null;
  owner_principal_id: string | null;
  credential_id: string | null;
  origin_connector_id: string | null;
  payload: Record<string, unknown>;
  created_at_ms: number;
}

export interface Approval {
  id: string;
  project_id: string;
  entity_kind: EntityKind;
  entity_id: string;
  principal_id: string;
  verdict: ApprovalVerdict;
  note: string | null;
  commit_sha: string | null;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface Room {
  id: string;
  project_id: string;
  slug: string;
  name: string;
  description: string;
  coordinator_watch: boolean;
  archived: boolean;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface Thread {
  id: string;
  project_id: string;
  scope_kind: ThreadScopeKind;
  room_id: string | null;
  entity_kind: EntityKind | null;
  entity_id: string | null;
  title: string;
  root_message_id: string | null;
  promoted_entity_kind: EntityKind | null;
  promoted_entity_id: string | null;
  status: ThreadStatus;
  next_msg_seq: number;
  created_by: string | null;
  created_at_ms: number;
  updated_at_ms: number;
  last_message_at_ms: number | null;
}

export interface ThreadSubscription {
  thread_id: string;
  principal_id: string;
  state: SubscriptionState;
  reason: string;
  last_read_message_id: string | null;
  last_read_seq: number;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface Message {
  id: string;
  project_id: string;
  thread_id: string;
  seq_in_thread: number;
  author_principal_id: string | null;
  on_behalf_of_principal_id: string | null;
  body: string;
  mentions: string[];
  reply_to_message_id: string | null;
  promoted_to_kind: EntityKind | null;
  promoted_to_id: string | null;
  edited_at_ms: number | null;
  deleted_at_ms: number | null;
  created_at_ms: number;
}

export interface AgentTelemetry {
  principal_id: string;
  project_id: string;
  presence_state: PresenceState;
  delivery_mode: DeliveryMode;
  short_term_pct: number | null;
  short_term_resets_at_ms: number | null;
  long_term_pct: number | null;
  long_term_resets_at_ms: number | null;
  quota_state: QuotaState;
  current_task_id: string | null;
  approval_summary: string | null;
  approval_since_ms: number | null;
  approval_source: string | null;
  last_heartbeat_at_ms: number;
  updated_at_ms: number;
}

export interface ProjectAgent {
  project_id: string;
  principal_id: string;
  handle: string;
  display_name: string;
  owner_principal_id: string | null;
  tool: string | null;
  role_profile: AgentRoleProfile;
  is_coordinator: boolean;
  pool_mode: PoolMode;
  max_concurrent_tasks: number;
  min_quota_pct: number | null;
  capabilities: string[];
  delivery_mode: DeliveryMode;
  session_id: string | null;
  worktree_path: string | null;
  active: boolean;
  joined_at_ms: number;
  left_at_ms: number | null;
}

export interface AgentRosterEntry extends ProjectAgent {
  telemetry: AgentTelemetry | null;
  active_lease_count: number;
}

export interface InboxItem {
  id: string;
  project_id: string;
  recipient_principal_id: string;
  tier: InboxTier;
  kind: string;
  entity_kind: EntityKind | null;
  entity_id: string | null;
  thread_id: string | null;
  message_id: string | null;
  payload: Record<string, unknown>;
  dedupe_key: string | null;
  created_at_ms: number;
  delivered_at_ms: number | null;
  read_at_ms: number | null;
  acked_at_ms: number | null;
  /** Populated on mobile when aggregating across multiple servers */
  server_id?: string;
  server_name?: string;
}

export interface CalmInboxResponse {
  blocking: InboxItem[];
  ready_fyi: InboxItem[];
  background: InboxItem[];
  counts: {
    blocking: number;
    ready_fyi: number;
    background: number;
    total: number;
  };
}

export interface TaskRollup {
  task_id: string;
  pct: number;
  done_subtasks: number;
  total_subtasks: number;
  ready_to_close: boolean;
  bucket: WorkflowBucket;
}

export interface EpicRollup {
  epic_id: string;
  code: string;
  title: string;
  outcome: string;
  pct: number;
  done_tasks: number;
  total_tasks: number;
  in_progress: number;
  in_review: number;
  stalled: number;
  open_questions: number;
  remaining_weight: number;
  ready_to_close: boolean;
}

export interface MilestoneRollup {
  milestone_id: string;
  code: string;
  title: string;
  pct: number;
  done_tasks: number;
  total_tasks: number;
  done_weight: number;
  total_weight: number;
  ready_to_close: boolean;
}

export type EtaBand =
  | { kind: "complete" }
  | { kind: "calibrating"; samples: number; min_required: number }
  | { kind: "estimate"; p50_ms: number; p85_ms: number; active_workers: number }
  | {
      kind: "blocked";
      blocking_questions: string[];
      unblocked_p50_ms: number | null;
      unblocked_p85_ms: number | null;
    };

export interface BurnupPoint {
  bucket_ms: number;
  total_scope_weight: number;
  done_weight: number;
}

export interface BurnupSeries {
  points: BurnupPoint[];
  scope_added_weight: number;
  total_weight: number;
  done_weight: number;
}

export interface CriticalPath {
  chain: string[];
  bottleneck_head: string | null;
}

export interface NextDeliverable {
  epic_id: string;
  code: string;
  title: string;
  outcome: string;
  remaining_tasks: number;
  remaining_weight: number;
  pct: number;
}

export interface ProjectOverviewMetrics {
  milestone_rollups: MilestoneRollup[];
  epic_rollups: EpicRollup[];
  task_rollups: TaskRollup[];
  eta_summary: EtaBand;
  burnup: BurnupSeries;
  critical_path: CriticalPath;
  next_deliverable: NextDeliverable | null;
}

export interface ProjectOverviewResponse {
  project: Project;
  milestones: Milestone[];
  epics: Epic[];
  tasks: Task[];
  metrics: ProjectOverviewMetrics;
  insights_count: number;
}

export interface SearchHit {
  entity_kind: SearchEntityKind;
  entity_id: string;
  code: string;
  title: string;
  snippet: string;
  rank: number;
}

export interface InsightRecommendationItem {
  id: string;
  kind: "task" | "decision" | "harness_tweak" | "prune";
  title: string;
  rationale: string;
  severity?: string;
  status?: "open" | "promoted" | "dismissed";
  target_entity_id?: string | null;
  promoted_entity_kind?: string | null;
  promoted_entity_id?: string | null;
  promoted?: boolean;
}

export interface InsightReport {
  id: string;
  title: string;
  summary: string;
  created_at_ms: number;
  metrics: Array<{ label: string; value: string; tone?: "ok" | "warn" | "bad" }>;
  recommendations: InsightRecommendationItem[];
}

export interface PromoteInsightRecommendationResponse {
  recommendation: InsightRecommendationItem;
  promoted_entity_kind: string;
  promoted_entity_id: string;
}

// --- Governance: Credentials, Invites, Harnesses & Analyst ---

export type CredentialKind =
  | "local_auto"
  | "web_session"
  | "user_device"
  | "agent_spawner"
  | "agent_session"
  | "agent_pat"
  | "subagent_ro";

export interface SpawnerPolicy {
  allowed_roles: AgentRoleProfile[];
  allowed_pools: PoolMode[];
  max_session_ttl_secs: number;
  max_active_sessions: number;
}

export type DeviceGrantKind =
  | "agent_spawner"
  | "human_step_up"
  | "human_tui_session"
  | "user_device";

export interface DeviceCodeInfo {
  user_code: string;
  client_name: string;
  grant_kind: DeviceGrantKind;
  action_hint: string | null;
  policy: SpawnerPolicy | null;
  status: "pending" | "approved" | "denied" | "expired" | string;
  expires_at_ms: number;
}

export interface CredentialRecord {
  id: string;
  principal_id: string;
  owner_principal_id: string | null;
  kind: CredentialKind;
  token_prefix: string;
  name: string;
  scopes: string[];
  project_id: string | null;
  session_id: string | null;
  parent_session_id: string | null;
  parent_credential_id?: string | null;
  policy_json?: SpawnerPolicy | null;
  sliding_ttl_secs: number;
  idle_expires_at_ms: number;
  absolute_expires_at_ms: number;
  last_used_at_ms: number | null;
  revoked_at_ms: number | null;
  revoked_by: string | null;
  created_at_ms: number;
}

export interface MintAgentTokenResponse {
  credential: CredentialRecord;
  token: string;
}

export interface RevokeCredentialResponse {
  revoked: boolean;
  closed_streams: number;
  revoked_children?: number;
}

export interface InviteRecord {
  id: string;
  server_role: ServerRole;
  project_id: string | null;
  project_role: ProjectRole | null;
  suggested_handle: string | null;
  email_hint: string | null;
  created_by: string;
  expires_at_ms: number;
  consumed_at_ms: number | null;
  consumed_by: string | null;
  created_at_ms: number;
}

export interface CreateInviteResponse {
  invite: InviteRecord;
  invite_token: string;
  invite_url: string;
}

export type PolicyLayer =
  | "org_baseline"
  | "server_preset"
  | "repo_yaml"
  | "project_db";

export type HarnessPreset =
  | "minimal"
  | "solo_subagent_review"
  | "cross_tool_adversarial"
  | "autonomous_specialists"
  | "risk_tiered"
  | "team_peer_review"
  | "multi_specialist";

export type IndependenceLevel =
  | "distinct_session"
  | "distinct_tool"
  | "distinct_owner";

export type MergeTrigger =
  | "manual"
  | "auto_after_ci"
  | "auto_after_peer_review"
  | "human_approval_then_auto_merge";

export type HarnessGateKind =
  | {
      kind: "deterministic_check";
      commands: string[];
      require_github_ci: boolean;
    }
  | {
      kind: "independent_review";
      independence: IndependenceLevel;
      require_subagent_ro: boolean;
    }
  | {
      kind: "specialist_pipeline";
      specialists: string[];
      spawn_fix_subtasks: boolean;
    }
  | {
      kind: "human_approval";
      min_approvals: number;
      require_project_admin: boolean;
    }
  | {
      kind: "pr_merge";
      trigger: MergeTrigger;
      require_small_pr: boolean;
    };

export interface ScopeMatcherSpec {
  entity_kinds: string[];
  path_globs: string[];
  area_tags: string[];
  min_priority: number | null;
  min_size: string | null;
}

export interface HarnessRule {
  id: string;
  name: string;
  scope: ScopeMatcherSpec;
  gate: HarnessGateKind;
  required: boolean;
  locked: boolean;
}

export interface HarnessPolicySpec {
  version: number;
  auto_complete_on_pass: boolean;
  max_gate_retries: number;
  rules: HarnessRule[];
  disabled_rules?: string[];
}

export interface CompiledHarness {
  version: number;
  auto_complete_on_pass: boolean;
  max_gate_retries: number;
  rules: HarnessRule[];
  locked_rule_ids: string[];
  locked_max_gate_retries: number | null;
  applied_layers: PolicyLayer[];
}

export interface StoredPolicyLayer {
  id: string;
  project_id: string;
  layer: PolicyLayer;
  locked: boolean;
  yaml_text: string;
  trusted_source: string;
  updated_by: string;
  updated_at_ms: number;
}

export interface HarnessPresetInfo {
  preset: HarnessPreset | string;
  label?: string;
  description?: string;
  autonomous?: boolean;
  recommended?: boolean;
  spec: HarnessPolicySpec;
  yaml: string;
  /** Optional legacy fields returned by older server versions */
  id?: HarnessPreset | string;
  policy?: HarnessPolicySpec;
  compiled?: CompiledHarness;
}

export type HarnessPresetEntry = HarnessPresetInfo;

export interface ProjectHarnessResponse {
  layers: StoredPolicyLayer[];
  compiled: CompiledHarness;
}

export interface PutHarnessLayerResponse {
  layer: StoredPolicyLayer;
  compiled: CompiledHarness;
}

export interface JoinAgentResponse {
  agent: ProjectAgent;
  principal?: Principal;
  credential?: CredentialRecord;
  token: string;
  subagent_ro?: boolean;
}

export interface RunAnalystResponse {
  skipped: boolean;
  reason?: string;
  meaningful_events?: number;
  report: unknown | null;
}

// --- Linked External Identities & External Sync / Quarantine ---

export interface ExternalIdentity {
  id: string;
  principal_id: string;
  provider: string; // "github" | "linear" | "google"
  external_user_id: string;
  external_handle: string | null;
  email: string | null;
  verified: boolean;
  linked_at_ms: number;
}

export interface ExternalIdentitiesResponse {
  identities: ExternalIdentity[];
  gh_cli_available: boolean;
}

export type SyncProvider = "github" | "linear";

export interface ProjectConnector {
  id: string;
  project_id: string;
  provider: SyncProvider;
  name: string;
  config_json: Record<string, unknown>;
  has_secret: boolean;
  inbound_trust_policy: InboundTrustPolicy;
  enabled: boolean;
  created_at_ms: number;
  updated_at_ms: number;
}

export interface QuarantineItem {
  id: string;
  connector_id: string;
  project_id: string;
  external_id: string;
  external_url: string;
  external_author_id: string;
  external_author_handle: string | null;
  payload_kind: string;
  payload_json: Record<string, unknown>;
  reason: string;
  status: "pending" | "promoted" | "dismissed";
  decided_by: string | null;
  decided_at_ms: number | null;
  created_at_ms: number;
}
