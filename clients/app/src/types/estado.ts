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
  | "decision";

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
  | "message";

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

export interface CreatePairResponse {
  code: string;
  pair_url: string;
  qr_svg: string;
  expires_at_ms: number;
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

export interface Project {
  id: string;
  slug: string;
  name: string;
  description: string;
  root_path: string | null;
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

export interface InsightReport {
  id: string;
  title: string;
  summary: string;
  created_at_ms: number;
  metrics: Array<{ label: string; value: string; tone?: "ok" | "warn" | "bad" }>;
  recommendations: Array<{
    id: string;
    kind: "task" | "decision" | "harness_tweak";
    title: string;
    rationale: string;
    promoted?: boolean;
  }>;
}
