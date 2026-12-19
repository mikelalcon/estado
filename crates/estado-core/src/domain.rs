//! Core domain entities, enums, and invariants for Estado v2.

use crate::ids::{
    ApprovalId, ArtifactId, CapsuleId, DecisionId, EpicId, EventId, MessageId, MilestoneId,
    PrincipalId, ProjectId, QuestionId, RoomId, TaskId, ThreadId,
};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Caller attribution recorded on every canonical event and mutation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActorContext {
    pub actor_principal_id: PrincipalId,
    pub owner_principal_id: Option<PrincipalId>,
    pub credential_id: Option<String>,
}

impl ActorContext {
    pub fn human(principal_id: PrincipalId) -> Self {
        Self {
            actor_principal_id: principal_id,
            owner_principal_id: None,
            credential_id: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrincipalKind {
    Human,
    Agent,
}

impl PrincipalKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
        }
    }
}

impl FromStr for PrincipalKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "human" => Ok(Self::Human),
            "agent" => Ok(Self::Agent),
            _ => Err(format!("invalid principal kind: {s:?}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Principal {
    pub id: PrincipalId,
    pub kind: PrincipalKind,
    pub handle: String,
    pub display_name: String,
    pub owner_principal_id: Option<PrincipalId>,
    pub color: Option<String>,
    pub active: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CodeMode {
    LocalGit,
    Github,
}

impl CodeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalGit => "local_git",
            Self::Github => "github",
        }
    }
}

impl FromStr for CodeMode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "local_git" => Ok(Self::LocalGit),
            "github" => Ok(Self::Github),
            _ => Err(format!(
                "invalid code mode: {s:?} (expected local_git or github)"
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboundTrustPolicy {
    ProjectMembersOnly,
    RepoCollaborators,
    OutboundOnly,
}

impl InboundTrustPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProjectMembersOnly => "project_members_only",
            Self::RepoCollaborators => "repo_collaborators",
            Self::OutboundOnly => "outbound_only",
        }
    }
}

impl FromStr for InboundTrustPolicy {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "project_members_only" => Ok(Self::ProjectMembersOnly),
            "repo_collaborators" => Ok(Self::RepoCollaborators),
            "outbound_only" => Ok(Self::OutboundOnly),
            _ => Err(format!("invalid inbound trust policy: {s:?}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    pub id: ProjectId,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub root_path: Option<String>,
    #[serde(default)]
    pub git_remote: Option<String>,
    pub code_mode: CodeMode,
    pub paused: bool,
    pub paused_reason: Option<String>,
    pub paused_at_ms: Option<i64>,
    pub patrol_interval_secs: i64,
    pub inbound_trust_policy: InboundTrustPolicy,
    pub max_gate_retries: u32,
    pub version: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MilestoneStatus {
    Open,
    Done,
    Cancelled,
}

impl MilestoneStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }
}

impl FromStr for MilestoneStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "open" => Ok(Self::Open),
            "done" => Ok(Self::Done),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(format!("invalid milestone status: {s:?}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Milestone {
    pub id: MilestoneId,
    pub project_id: ProjectId,
    pub num: u32,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub target_date: Option<String>,
    pub status: MilestoneStatus,
    pub sort_order: i32,
    pub version: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub closed_at_ms: Option<i64>,
}

impl Milestone {
    pub fn code(&self) -> String {
        format!("MS{}", self.num)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EpicStatus {
    Defined,
    InProgress,
    InReview,
    Stalled,
    Done,
    Cancelled,
}

impl EpicStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Defined => "defined",
            Self::InProgress => "in_progress",
            Self::InReview => "in_review",
            Self::Stalled => "stalled",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
        }
    }
}

impl FromStr for EpicStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "defined" => Ok(Self::Defined),
            "in_progress" => Ok(Self::InProgress),
            "in_review" => Ok(Self::InReview),
            "stalled" => Ok(Self::Stalled),
            "done" => Ok(Self::Done),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(format!("invalid epic status: {s:?}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Epic {
    pub id: EpicId,
    pub project_id: ProjectId,
    pub num: u32,
    pub milestone_id: Option<MilestoneId>,
    pub title: String,
    pub outcome: String,
    pub description: String,
    pub status: EpicStatus,
    pub priority: u8,
    pub sort_order: i32,
    pub version: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub closed_at_ms: Option<i64>,
}

impl Epic {
    pub fn code(&self) -> String {
        format!("E{}", self.num)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Defined,
    InProgress,
    InReview,
    Stalled,
    Done,
    Cancelled,
    Failed,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Defined => "defined",
            Self::InProgress => "in_progress",
            Self::InReview => "in_review",
            Self::Stalled => "stalled",
            Self::Done => "done",
            Self::Cancelled => "cancelled",
            Self::Failed => "failed",
        }
    }

    pub fn is_active_work(self) -> bool {
        matches!(
            self,
            Self::InProgress | Self::InReview | Self::Stalled | Self::Failed
        )
    }

    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Cancelled)
    }

    pub fn bucket(self) -> WorkflowBucket {
        match self {
            Self::InProgress | Self::InReview | Self::Stalled | Self::Failed => {
                WorkflowBucket::InProgress
            }
            Self::Defined => WorkflowBucket::Pending,
            Self::Done | Self::Cancelled => WorkflowBucket::Done,
        }
    }
}

impl FromStr for TaskStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "defined" => Ok(Self::Defined),
            "in_progress" => Ok(Self::InProgress),
            "in_review" => Ok(Self::InReview),
            "stalled" => Ok(Self::Stalled),
            "done" => Ok(Self::Done),
            "cancelled" => Ok(Self::Cancelled),
            "failed" => Ok(Self::Failed),
            _ => Err(format!("invalid task status: {s:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowBucket {
    InProgress,
    Pending,
    Done,
}

/// Anchored relative T-shirt effort size (weights: XS=1, S=2, M=4, L=8, XL=16).
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
pub enum TaskSize {
    XS,
    S,
    #[default]
    M,
    L,
    XL,
}

impl TaskSize {
    pub const fn weight(self) -> u32 {
        match self {
            Self::XS => 1,
            Self::S => 2,
            Self::M => 4,
            Self::L => 8,
            Self::XL => 16,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::XS => "XS",
            Self::S => "S",
            Self::M => "M",
            Self::L => "L",
            Self::XL => "XL",
        }
    }
}

impl fmt::Display for TaskSize {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaskSize {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_uppercase().as_str() {
            "XS" => Ok(Self::XS),
            "S" => Ok(Self::S),
            "M" => Ok(Self::M),
            "L" => Ok(Self::L),
            "XL" => Ok(Self::XL),
            _ => Err(format!(
                "invalid task size: {s:?} (expected XS, S, M, L, XL)"
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: TaskId,
    pub project_id: ProjectId,
    pub epic_id: Option<EpicId>,
    pub milestone_id: Option<MilestoneId>,
    pub parent_task_id: Option<TaskId>,
    pub task_num: u32,
    pub sub_num: Option<u32>,
    pub code: String,
    pub title: String,
    pub description: String,
    pub status: TaskStatus,
    pub priority: u8,
    pub size: TaskSize,
    pub area_tags: Vec<String>,
    pub pct: u8,
    pub status_msg: Option<String>,
    pub stall_reason: Option<String>,
    pub stall_question_id: Option<QuestionId>,
    pub assignee_principal_id: Option<PrincipalId>,
    pub created_by_principal_id: Option<PrincipalId>,
    pub active_ms_accum: i64,
    pub blocked_ms_accum: i64,
    pub pace_drift_level: u8,
    pub branch: Option<String>,
    pub commit_sha: Option<String>,
    pub pr_url: Option<String>,
    pub no_commit: bool,
    pub review_cycle: u32,
    pub harness_retry_count: u32,
    pub completed_at_ms: Option<i64>,
    pub deleted_at_ms: Option<i64>,
    pub version: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl Task {
    /// Strict <= 99% / 100% invariant for a single leaf task.
    pub fn effective_pct(&self) -> u8 {
        match self.status {
            TaskStatus::Defined => 0,
            TaskStatus::Done => 100,
            TaskStatus::InProgress
            | TaskStatus::InReview
            | TaskStatus::Stalled
            | TaskStatus::Failed
            | TaskStatus::Cancelled => self.pct.min(99),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskLease {
    pub task_id: TaskId,
    pub project_id: ProjectId,
    pub holder_principal_id: PrincipalId,
    pub credential_id: Option<String>,
    pub lease_token: String,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
    pub acquired_at_ms: i64,
    pub renewed_at_ms: i64,
    pub expires_at_ms: i64,
    pub version: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskDependency {
    pub project_id: ProjectId,
    pub task_id: TaskId,
    pub depends_on_task_id: TaskId,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskStateSpan {
    pub id: String,
    pub project_id: ProjectId,
    pub task_id: TaskId,
    pub status: TaskStatus,
    pub stall_kind: Option<String>,
    pub stall_question_id: Option<QuestionId>,
    pub actor_principal_id: Option<PrincipalId>,
    pub started_at_ms: i64,
    pub ended_at_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScopeLedgerReason {
    Created,
    Resized,
    Completed,
    Reopened,
    Cancelled,
    Deleted,
    MovedScope,
}

impl ScopeLedgerReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Resized => "resized",
            Self::Completed => "completed",
            Self::Reopened => "reopened",
            Self::Cancelled => "cancelled",
            Self::Deleted => "deleted",
            Self::MovedScope => "moved_scope",
        }
    }
}

impl FromStr for ScopeLedgerReason {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "created" => Ok(Self::Created),
            "resized" => Ok(Self::Resized),
            "completed" => Ok(Self::Completed),
            "reopened" => Ok(Self::Reopened),
            "cancelled" => Ok(Self::Cancelled),
            "deleted" => Ok(Self::Deleted),
            "moved_scope" => Ok(Self::MovedScope),
            _ => Err(format!("invalid scope_ledger reason: {s:?}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeLedgerEntry {
    pub id: String,
    pub project_id: ProjectId,
    pub milestone_id: Option<MilestoneId>,
    pub epic_id: Option<EpicId>,
    pub task_id: TaskId,
    pub delta_total_weight: i32,
    pub delta_done_weight: i32,
    pub reason: ScopeLedgerReason,
    pub event_seq: i64,
    pub created_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntityKind {
    Milestone,
    Epic,
    Task,
    Question,
    Decision,
    Artifact,
}

impl EntityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Milestone => "milestone",
            Self::Epic => "epic",
            Self::Task => "task",
            Self::Question => "question",
            Self::Decision => "decision",
            Self::Artifact => "artifact",
        }
    }
}

impl FromStr for EntityKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "milestone" => Ok(Self::Milestone),
            "epic" => Ok(Self::Epic),
            "task" => Ok(Self::Task),
            "question" => Ok(Self::Question),
            "decision" => Ok(Self::Decision),
            "artifact" => Ok(Self::Artifact),
            _ => Err(format!("invalid entity kind: {s:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapsuleEntityKind {
    Epic,
    Task,
}

impl CapsuleEntityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Epic => "epic",
            Self::Task => "task",
        }
    }
}

impl FromStr for CapsuleEntityKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "epic" => Ok(Self::Epic),
            "task" => Ok(Self::Task),
            _ => Err(format!("invalid capsule entity kind: {s:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TestStatus {
    #[default]
    Unknown,
    Passing,
    Failing,
    Skipped,
}

impl TestStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Passing => "passing",
            Self::Failing => "failing",
            Self::Skipped => "skipped",
        }
    }
}

impl FromStr for TestStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "unknown" => Ok(Self::Unknown),
            "passing" | "pass" => Ok(Self::Passing),
            "failing" | "fail" => Ok(Self::Failing),
            "skipped" | "not_run" => Ok(Self::Skipped),
            _ => Err(format!("invalid test status: {s:?}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextCapsule {
    pub id: CapsuleId,
    pub project_id: ProjectId,
    pub entity_kind: CapsuleEntityKind,
    pub entity_id: String,
    pub goal: String,
    pub acceptance_criteria: String,
    pub plan_md: String,
    pub linked_decisions: Vec<String>,
    pub linked_questions: Vec<String>,
    pub branch: Option<String>,
    pub commit_sha: Option<String>,
    pub pr_url: Option<String>,
    pub files_touched: Vec<String>,
    pub test_status: TestStatus,
    pub test_summary: Option<String>,
    pub remaining_steps: Vec<String>,
    pub pitfalls: Vec<String>,
    pub checkpoint_note: Option<String>,
    pub checkpointed_by: Option<PrincipalId>,
    pub checkpointed_at_ms: Option<i64>,
    pub version: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionState {
    Open,
    Answered,
    Retired,
}

impl QuestionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Answered => "answered",
            Self::Retired => "retired",
        }
    }
}

impl FromStr for QuestionState {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "open" => Ok(Self::Open),
            "answered" => Ok(Self::Answered),
            "retired" => Ok(Self::Retired),
            _ => Err(format!("invalid question state: {s:?}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub id: QuestionId,
    pub project_id: ProjectId,
    pub num: u32,
    pub task_id: Option<TaskId>,
    pub epic_id: Option<EpicId>,
    pub title: String,
    pub why: String,
    pub body: String,
    pub options: Vec<String>,
    pub state: QuestionState,
    pub priority: u8,
    /// Derived from `priority` (D47): `priority == 0`. Kept for API compatibility;
    /// decide urgency with [`Question::is_blocking`], not this stored flag.
    pub blocking: bool,
    pub current_pick: Option<String>,
    pub current_pick_sure: Option<u8>,
    pub current_pick_by: Option<PrincipalId>,
    pub answer_summary: Option<String>,
    pub answered_by: Option<PrincipalId>,
    pub retire_reason: Option<String>,
    pub asked_by: Option<PrincipalId>,
    pub version: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub resolved_at_ms: Option<i64>,
}

/// D47: question urgency comes from priority alone. Only P0 questions are
/// blocking (they page humans); P1-P3 questions are quiet.
pub fn is_blocking_question_priority(priority: u8) -> bool {
    priority == 0
}

impl Question {
    pub fn code(&self) -> String {
        format!("Q{}", self.num)
    }

    /// Whether this question needs a human now (P0). See [`is_blocking_question_priority`].
    pub fn is_blocking(&self) -> bool {
        is_blocking_question_priority(self.priority)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickHistoryEntry {
    pub id: String,
    pub project_id: ProjectId,
    pub question_id: QuestionId,
    pub principal_id: Option<PrincipalId>,
    pub pick_text: String,
    pub sure_pct: u8,
    pub rationale: Option<String>,
    pub created_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionStatus {
    Proposed,
    Accepted,
    Superseded,
    Rejected,
}

impl DecisionStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Proposed => "proposed",
            Self::Accepted => "accepted",
            Self::Superseded => "superseded",
            Self::Rejected => "rejected",
        }
    }
}

impl FromStr for DecisionStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "proposed" => Ok(Self::Proposed),
            "accepted" => Ok(Self::Accepted),
            "superseded" => Ok(Self::Superseded),
            "rejected" => Ok(Self::Rejected),
            _ => Err(format!("invalid decision status: {s:?}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub id: DecisionId,
    pub project_id: ProjectId,
    pub num: u32,
    pub question_id: Option<QuestionId>,
    pub task_id: Option<TaskId>,
    pub epic_id: Option<EpicId>,
    pub title: String,
    pub body: String,
    pub alternatives: Vec<String>,
    pub status: DecisionStatus,
    pub superseded_by_decision_id: Option<DecisionId>,
    pub decided_by: Option<PrincipalId>,
    pub version: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

impl Decision {
    pub fn code(&self) -> String {
        format!("D{}", self.num)
    }
}

/// Maximum inline Markdown payload size for a single Artifact (256 KiB).
pub const MAX_ARTIFACT_CONTENT_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Plan,
    Report,
    Spec,
    Review,
    Verification,
    DiffSummary,
    Attachment,
}

impl ArtifactKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plan => "plan",
            Self::Report => "report",
            Self::Spec => "spec",
            Self::Review => "review",
            Self::Verification => "verification",
            Self::DiffSummary => "diff_summary",
            Self::Attachment => "attachment",
        }
    }
}

impl FromStr for ArtifactKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "plan" => Ok(Self::Plan),
            "report" => Ok(Self::Report),
            "spec" => Ok(Self::Spec),
            "review" => Ok(Self::Review),
            "verification" => Ok(Self::Verification),
            "diff_summary" | "diff-summary" => Ok(Self::DiffSummary),
            "attachment" => Ok(Self::Attachment),
            _ => Err(format!(
                "invalid artifact kind: {s:?} (expected plan|report|spec|review|verification|diff_summary|attachment)"
            )),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactStatus {
    #[default]
    Draft,
    InReview,
    Approved,
    Superseded,
    Archived,
}

impl ArtifactStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::InReview => "in_review",
            Self::Approved => "approved",
            Self::Superseded => "superseded",
            Self::Archived => "archived",
        }
    }
}

impl FromStr for ArtifactStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "draft" => Ok(Self::Draft),
            "in_review" | "in-review" => Ok(Self::InReview),
            "approved" => Ok(Self::Approved),
            "superseded" => Ok(Self::Superseded),
            "archived" => Ok(Self::Archived),
            _ => Err(format!(
                "invalid artifact status: {s:?} (expected draft|in_review|approved|superseded|archived)"
            )),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub id: ArtifactId,
    pub project_id: ProjectId,
    pub num: u32,
    pub kind: ArtifactKind,
    pub status: ArtifactStatus,
    pub title: String,
    pub summary: String,
    pub content_md: String,
    pub mime_type: String,
    pub repo_path: Option<String>,
    pub external_url: Option<String>,
    pub entity_kind: Option<EntityKind>,
    pub entity_id: Option<String>,
    pub commit_sha: Option<String>,
    pub version: i64,
    pub supersedes_artifact_id: Option<ArtifactId>,
    pub created_by: Option<PrincipalId>,
    pub updated_by: Option<PrincipalId>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub deleted_at_ms: Option<i64>,
}

impl Artifact {
    pub fn code(&self) -> String {
        format!("A{}", self.num)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRevision {
    pub id: String,
    pub artifact_id: ArtifactId,
    pub project_id: ProjectId,
    pub version: i64,
    pub status: ArtifactStatus,
    pub title: String,
    pub summary: String,
    pub content_md: String,
    pub commit_sha: Option<String>,
    pub edited_by: Option<PrincipalId>,
    pub created_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalVerdict {
    Pending,
    Approved,
    ChangesRequested,
    Rejected,
}

impl ApprovalVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::ChangesRequested => "changes_requested",
            Self::Rejected => "rejected",
        }
    }
}

impl FromStr for ApprovalVerdict {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "changes_requested" => Ok(Self::ChangesRequested),
            "rejected" => Ok(Self::Rejected),
            _ => Err(format!("invalid approval verdict: {s:?}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub id: ApprovalId,
    pub project_id: ProjectId,
    pub entity_kind: EntityKind,
    pub entity_id: String,
    pub principal_id: PrincipalId,
    pub verdict: ApprovalVerdict,
    pub note: Option<String>,
    pub commit_sha: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Room {
    pub id: RoomId,
    pub project_id: ProjectId,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub coordinator_watch: bool,
    pub archived: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadScopeKind {
    Room,
    Entity,
}

impl ThreadScopeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Room => "room",
            Self::Entity => "entity",
        }
    }
}

impl FromStr for ThreadScopeKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "room" => Ok(Self::Room),
            "entity" => Ok(Self::Entity),
            _ => Err(format!("invalid thread scope kind: {s:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    Open,
    Resolved,
    Archived,
}

impl ThreadStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Resolved => "resolved",
            Self::Archived => "archived",
        }
    }
}

impl FromStr for ThreadStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "open" => Ok(Self::Open),
            "resolved" => Ok(Self::Resolved),
            "archived" => Ok(Self::Archived),
            _ => Err(format!("invalid thread status: {s:?}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thread {
    pub id: ThreadId,
    pub project_id: ProjectId,
    pub scope_kind: ThreadScopeKind,
    pub room_id: Option<RoomId>,
    pub entity_kind: Option<EntityKind>,
    pub entity_id: Option<String>,
    pub title: String,
    pub root_message_id: Option<MessageId>,
    pub promoted_entity_kind: Option<EntityKind>,
    pub promoted_entity_id: Option<String>,
    pub status: ThreadStatus,
    pub next_msg_seq: i64,
    pub created_by: Option<PrincipalId>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub last_message_at_ms: Option<i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SubscriptionState {
    Subscribed,
    Muted,
}

impl SubscriptionState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Subscribed => "subscribed",
            Self::Muted => "muted",
        }
    }
}

impl FromStr for SubscriptionState {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "subscribed" => Ok(Self::Subscribed),
            "muted" => Ok(Self::Muted),
            _ => Err(format!("invalid subscription state: {s:?}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadSubscription {
    pub thread_id: ThreadId,
    pub principal_id: PrincipalId,
    pub state: SubscriptionState,
    pub reason: String,
    pub last_read_message_id: Option<MessageId>,
    pub last_read_seq: i64,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub id: MessageId,
    pub project_id: ProjectId,
    pub thread_id: ThreadId,
    pub seq_in_thread: i64,
    pub author_principal_id: Option<PrincipalId>,
    pub on_behalf_of_principal_id: Option<PrincipalId>,
    pub body: String,
    pub mentions: Vec<String>,
    pub reply_to_message_id: Option<MessageId>,
    pub promoted_to_kind: Option<EntityKind>,
    pub promoted_to_id: Option<String>,
    pub edited_at_ms: Option<i64>,
    pub deleted_at_ms: Option<i64>,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub id: EventId,
    pub project_id: ProjectId,
    pub seq: i64,
    pub kind: String,
    pub entity_kind: Option<String>,
    pub entity_id: Option<String>,
    pub actor_principal_id: PrincipalId,
    pub owner_principal_id: Option<PrincipalId>,
    pub credential_id: Option<String>,
    pub origin_connector_id: Option<String>,
    pub payload: serde_json::Value,
    pub created_at_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchEntityKind {
    Epic,
    Task,
    Question,
    Decision,
    Capsule,
    Message,
    Artifact,
}

impl SearchEntityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Epic => "epic",
            Self::Task => "task",
            Self::Question => "question",
            Self::Decision => "decision",
            Self::Capsule => "capsule",
            Self::Message => "message",
            Self::Artifact => "artifact",
        }
    }
}

impl FromStr for SearchEntityKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "epic" => Ok(Self::Epic),
            "task" => Ok(Self::Task),
            "question" => Ok(Self::Question),
            "decision" => Ok(Self::Decision),
            "capsule" => Ok(Self::Capsule),
            "message" => Ok(Self::Message),
            "artifact" => Ok(Self::Artifact),
            _ => Err(format!("invalid search entity kind: {s:?}")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchHit {
    pub entity_kind: SearchEntityKind,
    pub entity_id: String,
    pub code: String,
    pub title: String,
    pub snippet: String,
    pub rank: f64,
}
