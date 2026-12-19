//! Pluggable synchronous `Storage` supertrait and backend-agnostic conformance suite.

pub mod conformance;
pub mod phase2;

pub use phase2::{
    CoordinatorTransferResult, CreateCredentialInput, CreateDeviceCodeInput, CreateInviteInput,
    EnqueueInboxInput, IdentityStore, InboxStore, LinkExternalIdentityInput, PartyStore,
    UpsertProjectAgentInput, UpsertTelemetryInput,
};

use crate::domain::{
    ActorContext, Approval, ApprovalVerdict, Artifact, ArtifactKind, ArtifactRevision,
    ArtifactStatus, CapsuleEntityKind, CodeMode, ContextCapsule, Decision, DecisionStatus,
    EntityKind, Epic, EpicStatus, EventEnvelope, InboundTrustPolicy, Message, Milestone,
    MilestoneStatus, PickHistoryEntry, Principal, PrincipalKind, Project, Question, QuestionState,
    Room, ScopeLedgerEntry, SearchEntityKind, SearchHit, SubscriptionState, Task, TaskDependency,
    TaskLease, TaskSize, TaskStateSpan, TaskStatus, TestStatus, Thread, ThreadSubscription,
};
use crate::error::StorageResult;
use crate::ids::{
    ArtifactId, DecisionId, EpicId, MessageId, MilestoneId, PrincipalId, ProjectId, QuestionId,
    RoomId, TaskId, ThreadId,
};
use serde::{Deserialize, Deserializer, Serialize};
use std::path::Path;
use std::time::Duration;

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

// ---------------------------------------------------------------------------
// Input / Filter / Outcome DTOs
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnsurePrincipalInput {
    pub kind: PrincipalKind,
    pub handle: String,
    pub display_name: String,
    pub owner_principal_id: Option<PrincipalId>,
    pub color: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateProjectInput {
    pub slug: String,
    pub name: String,
    pub description: String,
    pub root_path: Option<String>,
    #[serde(default)]
    pub git_remote: Option<String>,
    pub code_mode: CodeMode,
    pub inbound_trust_policy: InboundTrustPolicy,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UpdateProjectPatch {
    pub name: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub git_remote: Option<String>,
    pub code_mode: Option<CodeMode>,
    pub patrol_interval_secs: Option<i64>,
    pub inbound_trust_policy: Option<InboundTrustPolicy>,
    pub max_gate_retries: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateMilestoneInput {
    pub project_id: ProjectId,
    pub slug: String,
    pub title: String,
    pub description: String,
    pub target_date: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UpdateMilestonePatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub target_date: Option<Option<String>>,
    pub sort_order: Option<i32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateEpicInput {
    pub project_id: ProjectId,
    pub milestone_id: Option<MilestoneId>,
    pub title: String,
    pub outcome: String,
    pub description: String,
    pub priority: u8,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UpdateEpicPatch {
    pub title: Option<String>,
    pub outcome: Option<String>,
    pub description: Option<String>,
    pub priority: Option<u8>,
    pub status: Option<EpicStatus>,
    pub sort_order: Option<i32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateTaskInput {
    pub project_id: ProjectId,
    pub epic_id: Option<EpicId>,
    pub milestone_id: Option<MilestoneId>,
    pub title: String,
    pub description: String,
    pub priority: u8,
    pub size: TaskSize,
    pub area_tags: Vec<String>,
    pub assignee_principal_id: Option<PrincipalId>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateSubtaskInput {
    pub project_id: ProjectId,
    pub parent_task_id: TaskId,
    pub title: String,
    pub description: String,
    pub priority: u8,
    pub size: TaskSize,
    pub area_tags: Vec<String>,
    pub assignee_principal_id: Option<PrincipalId>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TaskFilter {
    pub epic_id: Option<EpicId>,
    pub milestone_id: Option<MilestoneId>,
    pub parent_task_id: Option<TaskId>,
    pub status: Option<TaskStatus>,
    pub include_deleted: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UpdateTaskPatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub priority: Option<u8>,
    pub size: Option<TaskSize>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub epic_id: Option<Option<EpicId>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub milestone_id: Option<Option<MilestoneId>>,
    pub area_tags: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub assignee_principal_id: Option<Option<PrincipalId>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub branch: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub commit_sha: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub pr_url: Option<Option<String>>,
    pub no_commit: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub status_msg: Option<Option<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum TaskTransition {
    Start,
    Progress {
        pct: u8,
        msg: String,
    },
    EnterReview {
        msg: Option<String>,
    },
    Stall {
        reason: String,
        question_id: Option<QuestionId>,
        stall_kind: Option<String>,
    },
    Resume {
        msg: Option<String>,
    },
    Fail {
        reason: String,
    },
    Cancel {
        reason: String,
    },
    Reopen,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClaimRequest {
    pub project_id: ProjectId,
    pub task_id: TaskId,
    pub lease_ttl_secs: i64,
    pub max_concurrent: Option<u32>,
    pub branch: Option<String>,
    pub worktree_path: Option<String>,
    pub force: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClaimOutcome {
    Claimed {
        task: Box<Task>,
        lease: TaskLease,
    },
    AlreadyClaimed {
        holder: PrincipalId,
        expires_at_ms: i64,
    },
    DependenciesUnmet {
        blocking_ids: Vec<TaskId>,
    },
    ConcurrencyLimit {
        active: u32,
        max: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletedSample {
    pub task_id: TaskId,
    pub size: TaskSize,
    pub active_ms: i64,
    pub completed_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpsertCapsuleInput {
    pub project_id: ProjectId,
    pub entity_kind: CapsuleEntityKind,
    pub entity_id: String,
    pub goal: Option<String>,
    pub acceptance_criteria: Option<String>,
    pub plan_md: Option<String>,
    pub linked_decisions: Option<Vec<String>>,
    pub linked_questions: Option<Vec<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CheckpointInput {
    pub project_id: ProjectId,
    pub entity_kind: CapsuleEntityKind,
    pub entity_id: String,
    pub branch: Option<String>,
    pub commit_sha: Option<String>,
    pub pr_url: Option<String>,
    pub files_touched: Vec<String>,
    pub test_status: TestStatus,
    pub test_summary: Option<String>,
    pub remaining_steps: Vec<String>,
    pub pitfalls: Vec<String>,
    pub note: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AskQuestionInput {
    pub project_id: ProjectId,
    pub task_id: Option<TaskId>,
    pub epic_id: Option<EpicId>,
    pub title: String,
    pub why: String,
    pub body: String,
    pub options: Vec<String>,
    pub priority: u8,
    /// Deprecated and ignored: storage derives `blocking` from `priority == 0` (D47).
    /// Callers that only know "this blocks" must pass `priority: 0`.
    pub blocking: bool,
    pub pick: Option<(String, u8)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateDecisionInput {
    pub project_id: ProjectId,
    pub question_id: Option<QuestionId>,
    pub task_id: Option<TaskId>,
    pub epic_id: Option<EpicId>,
    pub title: String,
    pub body: String,
    pub alternatives: Vec<String>,
    pub status: DecisionStatus,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RecordApprovalInput {
    pub project_id: ProjectId,
    pub entity_kind: EntityKind,
    pub entity_id: String,
    pub verdict: ApprovalVerdict,
    pub note: Option<String>,
    pub commit_sha: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateRoomInput {
    pub project_id: ProjectId,
    pub slug: String,
    pub name: String,
    pub description: String,
    pub coordinator_watch: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PostMessageInput {
    pub project_id: ProjectId,
    pub thread_id: ThreadId,
    pub body: String,
    pub mentions: Vec<PrincipalId>,
    pub reply_to_message_id: Option<MessageId>,
    pub on_behalf_of_principal_id: Option<PrincipalId>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PromoteMessageResult {
    pub message: Message,
    pub entity_kind: EntityKind,
    pub entity_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupReport {
    pub dest_path: String,
    pub size_bytes: u64,
    pub quick_check_ok: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectSnapshot {
    pub schema_version: u32,
    pub exported_at_ms: i64,
    pub project: Project,
    pub principals: Vec<Principal>,
    pub milestones: Vec<Milestone>,
    pub epics: Vec<Epic>,
    pub tasks: Vec<Task>,
    pub dependencies: Vec<TaskDependency>,
    pub state_spans: Vec<TaskStateSpan>,
    pub scope_ledger: Vec<ScopeLedgerEntry>,
    pub capsules: Vec<ContextCapsule>,
    pub questions: Vec<Question>,
    pub pick_history: Vec<PickHistoryEntry>,
    pub decisions: Vec<Decision>,
    pub approvals: Vec<Approval>,
    pub rooms: Vec<Room>,
    pub threads: Vec<Thread>,
    pub thread_subscriptions: Vec<ThreadSubscription>,
    pub messages: Vec<Message>,
    pub events: Vec<EventEnvelope>,
}

/// Blocking backfill-then-tail event stream returned by `EventStore::subscribe`.
pub trait EventStreamImpl: Send {
    fn recv_timeout(&mut self, timeout: Duration) -> StorageResult<Option<EventEnvelope>>;
}

pub struct EventStream {
    inner: Box<dyn EventStreamImpl>,
}

impl EventStream {
    pub fn new(inner: impl EventStreamImpl + 'static) -> Self {
        Self {
            inner: Box::new(inner),
        }
    }

    pub fn recv_timeout(&mut self, timeout: Duration) -> StorageResult<Option<EventEnvelope>> {
        self.inner.recv_timeout(timeout)
    }
}

// ---------------------------------------------------------------------------
// Object-Safe Storage Sub-Traits
// ---------------------------------------------------------------------------

pub trait ProjectStore: Send + Sync {
    fn ensure_principal(&self, input: EnsurePrincipalInput) -> StorageResult<Principal>;
    fn get_principal(&self, id: &PrincipalId) -> StorageResult<Principal>;
    fn get_principal_by_handle(&self, handle: &str) -> StorageResult<Option<Principal>>;
    fn create_project(
        &self,
        actor: &ActorContext,
        input: CreateProjectInput,
    ) -> StorageResult<Project>;
    fn get_project(&self, id: &ProjectId) -> StorageResult<Project>;
    fn get_project_by_slug(&self, slug: &str) -> StorageResult<Option<Project>>;
    fn list_projects(&self) -> StorageResult<Vec<Project>>;
    fn update_project(
        &self,
        actor: &ActorContext,
        id: &ProjectId,
        patch: UpdateProjectPatch,
        expected_version: i64,
    ) -> StorageResult<Project>;
    fn set_project_paused(
        &self,
        actor: &ActorContext,
        id: &ProjectId,
        paused: bool,
        reason: Option<String>,
    ) -> StorageResult<Project>;
    fn delete_project(&self, actor: &ActorContext, id: &ProjectId) -> StorageResult<()>;
}

pub trait WorkStore: Send + Sync {
    fn create_milestone(
        &self,
        actor: &ActorContext,
        input: CreateMilestoneInput,
    ) -> StorageResult<Milestone>;
    fn list_milestones(&self, project_id: &ProjectId) -> StorageResult<Vec<Milestone>>;
    fn update_milestone(
        &self,
        actor: &ActorContext,
        id: &MilestoneId,
        patch: UpdateMilestonePatch,
        expected_version: i64,
    ) -> StorageResult<Milestone>;
    fn complete_milestone(
        &self,
        actor: &ActorContext,
        id: &MilestoneId,
        force: bool,
    ) -> StorageResult<Milestone>;

    fn create_epic(&self, actor: &ActorContext, input: CreateEpicInput) -> StorageResult<Epic>;
    fn list_epics(&self, project_id: &ProjectId) -> StorageResult<Vec<Epic>>;
    fn update_epic(
        &self,
        actor: &ActorContext,
        id: &EpicId,
        patch: UpdateEpicPatch,
        expected_version: i64,
    ) -> StorageResult<Epic>;
    fn move_epic_milestone(
        &self,
        actor: &ActorContext,
        id: &EpicId,
        milestone_id: Option<MilestoneId>,
    ) -> StorageResult<Epic>;
    fn complete_epic(&self, actor: &ActorContext, id: &EpicId, force: bool) -> StorageResult<Epic>;

    fn create_task(&self, actor: &ActorContext, input: CreateTaskInput) -> StorageResult<Task>;
    fn create_subtask(
        &self,
        actor: &ActorContext,
        input: CreateSubtaskInput,
    ) -> StorageResult<Task>;
    fn get_task(&self, id: &TaskId) -> StorageResult<Task>;
    fn get_task_by_code(&self, project_id: &ProjectId, code: &str) -> StorageResult<Option<Task>>;
    fn list_tasks(&self, project_id: &ProjectId, filter: &TaskFilter) -> StorageResult<Vec<Task>>;
    fn update_task(
        &self,
        actor: &ActorContext,
        id: &TaskId,
        patch: UpdateTaskPatch,
        expected_version: i64,
    ) -> StorageResult<Task>;
    fn transition_task(
        &self,
        actor: &ActorContext,
        id: &TaskId,
        transition: TaskTransition,
        expected_version: Option<i64>,
    ) -> StorageResult<Task>;
    fn complete_task(
        &self,
        actor: &ActorContext,
        id: &TaskId,
        msg: Option<String>,
        force: bool,
    ) -> StorageResult<Task>;
    fn soft_delete_task(
        &self,
        actor: &ActorContext,
        id: &TaskId,
        reason: Option<String>,
    ) -> StorageResult<()>;

    fn add_dependency(
        &self,
        actor: &ActorContext,
        task_id: &TaskId,
        depends_on_task_id: &TaskId,
    ) -> StorageResult<TaskDependency>;
    fn remove_dependency(
        &self,
        actor: &ActorContext,
        task_id: &TaskId,
        depends_on_task_id: &TaskId,
    ) -> StorageResult<()>;
    fn list_dependencies(&self, project_id: &ProjectId) -> StorageResult<Vec<TaskDependency>>;

    fn claim_task(&self, actor: &ActorContext, req: ClaimRequest) -> StorageResult<ClaimOutcome>;
    fn renew_lease(
        &self,
        actor: &ActorContext,
        task_id: &TaskId,
        lease_token: &str,
        ttl_secs: i64,
    ) -> StorageResult<TaskLease>;
    fn release_lease(
        &self,
        actor: &ActorContext,
        task_id: &TaskId,
        lease_token: &str,
        target_status: TaskStatus,
        note: Option<String>,
    ) -> StorageResult<Task>;
    fn reap_expired_leases(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        now_ms: i64,
    ) -> StorageResult<Vec<TaskId>>;
    fn list_active_leases(
        &self,
        project_id: &ProjectId,
        now_ms: i64,
    ) -> StorageResult<Vec<TaskLease>>;

    fn list_state_spans(&self, project_id: &ProjectId) -> StorageResult<Vec<TaskStateSpan>>;
    fn list_scope_ledger(
        &self,
        project_id: &ProjectId,
        milestone_id: Option<&MilestoneId>,
    ) -> StorageResult<Vec<ScopeLedgerEntry>>;
    fn list_completed_samples(
        &self,
        project_id: &ProjectId,
        limit: usize,
    ) -> StorageResult<Vec<CompletedSample>>;
}

pub trait CapsuleStore: Send + Sync {
    fn upsert_capsule(
        &self,
        actor: &ActorContext,
        input: UpsertCapsuleInput,
        expected_version: Option<i64>,
    ) -> StorageResult<ContextCapsule>;
    fn record_checkpoint(
        &self,
        actor: &ActorContext,
        input: CheckpointInput,
    ) -> StorageResult<ContextCapsule>;
    fn get_capsule(
        &self,
        entity_kind: CapsuleEntityKind,
        entity_id: &str,
    ) -> StorageResult<Option<ContextCapsule>>;
}

pub trait CollabStore: Send + Sync {
    fn ask_question(
        &self,
        actor: &ActorContext,
        input: AskQuestionInput,
    ) -> StorageResult<Question>;
    fn propose_pick(
        &self,
        actor: &ActorContext,
        question_id: &QuestionId,
        pick_text: String,
        sure_pct: u8,
        rationale: Option<String>,
    ) -> StorageResult<Question>;
    fn answer_question(
        &self,
        actor: &ActorContext,
        question_id: &QuestionId,
        summary: String,
    ) -> StorageResult<Question>;
    fn retire_question(
        &self,
        actor: &ActorContext,
        question_id: &QuestionId,
        reason: String,
    ) -> StorageResult<Question>;
    fn list_questions(
        &self,
        project_id: &ProjectId,
        state: Option<QuestionState>,
    ) -> StorageResult<Vec<Question>>;
    fn get_question(&self, question_id: &QuestionId) -> StorageResult<Question>;
    fn list_pick_history(&self, question_id: &QuestionId) -> StorageResult<Vec<PickHistoryEntry>>;

    fn create_decision(
        &self,
        actor: &ActorContext,
        input: CreateDecisionInput,
    ) -> StorageResult<Decision>;
    fn update_decision(
        &self,
        _actor: &ActorContext,
        _decision_id: &DecisionId,
        _input: CreateDecisionInput,
    ) -> StorageResult<Decision> {
        Err(crate::error::StorageError::Validation(
            "update_decision not implemented".into(),
        ))
    }
    fn supersede_decision(
        &self,
        actor: &ActorContext,
        old_id: &DecisionId,
        new_id: &DecisionId,
    ) -> StorageResult<Decision>;
    fn list_decisions(&self, project_id: &ProjectId) -> StorageResult<Vec<Decision>>;

    fn record_approval(
        &self,
        actor: &ActorContext,
        input: RecordApprovalInput,
    ) -> StorageResult<Approval>;
    fn list_approvals(
        &self,
        project_id: &ProjectId,
        entity_kind: EntityKind,
        entity_id: &str,
    ) -> StorageResult<Vec<Approval>>;

    fn create_room(&self, actor: &ActorContext, input: CreateRoomInput) -> StorageResult<Room>;
    fn list_rooms(&self, project_id: &ProjectId) -> StorageResult<Vec<Room>>;
    fn archive_room(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        room_id: &RoomId,
    ) -> StorageResult<()>;
    fn delete_thread(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        thread_id: &ThreadId,
    ) -> StorageResult<()>;
    fn ensure_entity_thread(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        entity_kind: EntityKind,
        entity_id: &str,
    ) -> StorageResult<Thread>;
    fn create_room_thread(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        room_id: &RoomId,
        title: String,
    ) -> StorageResult<Thread>;
    fn list_threads(
        &self,
        project_id: &ProjectId,
        room_id: Option<&RoomId>,
    ) -> StorageResult<Vec<Thread>>;
    fn get_thread(&self, thread_id: &ThreadId) -> StorageResult<Thread>;
    fn post_message(&self, actor: &ActorContext, input: PostMessageInput)
    -> StorageResult<Message>;
    fn list_messages(&self, thread_id: &ThreadId) -> StorageResult<Vec<Message>>;
    fn set_thread_subscription(
        &self,
        thread_id: &ThreadId,
        principal_id: &PrincipalId,
        state: SubscriptionState,
        reason: String,
    ) -> StorageResult<ThreadSubscription>;
    fn list_thread_subscriptions(
        &self,
        thread_id: &ThreadId,
    ) -> StorageResult<Vec<ThreadSubscription>>;
    fn list_principal_subscriptions(
        &self,
        principal_id: &PrincipalId,
        project_id: &ProjectId,
    ) -> StorageResult<Vec<ThreadSubscription>>;
    fn mark_thread_read(
        &self,
        thread_id: &ThreadId,
        principal_id: &PrincipalId,
        last_read_seq: i64,
    ) -> StorageResult<()>;
    fn promote_message_to_entity(
        &self,
        actor: &ActorContext,
        message_id: &MessageId,
        target_kind: EntityKind,
        title: String,
    ) -> StorageResult<PromoteMessageResult>;
}

pub trait EventStore: Send + Sync {
    fn list_events(
        &self,
        project_id: &ProjectId,
        since_seq: i64,
        limit: usize,
    ) -> StorageResult<Vec<EventEnvelope>>;
    fn list_events_desc(
        &self,
        project_id: &ProjectId,
        since_seq: i64,
        limit: usize,
    ) -> StorageResult<Vec<EventEnvelope>> {
        let mut events = self.list_events(project_id, since_seq, limit)?;
        events.reverse();
        Ok(events)
    }
    fn latest_seq(&self, project_id: &ProjectId) -> StorageResult<i64>;
    fn subscribe(&self, project_id: &ProjectId, since_seq: i64) -> StorageResult<EventStream>;
}

pub trait SearchStore: Send + Sync {
    fn search(
        &self,
        project_id: &ProjectId,
        query: &str,
        kind_filter: Option<SearchEntityKind>,
        limit: usize,
        offset: usize,
    ) -> StorageResult<Vec<SearchHit>>;
    fn rebuild_search_index(&self) -> StorageResult<()>;
}

pub trait AdminStore: Send + Sync {
    fn db_path(&self) -> Option<&Path> {
        None
    }
    fn backup_to(&self, dest_path: &Path) -> StorageResult<BackupReport>;
    fn export_snapshot(&self, project_id: &ProjectId) -> StorageResult<ProjectSnapshot>;
    fn import_snapshot(
        &self,
        actor: &ActorContext,
        snapshot: &ProjectSnapshot,
    ) -> StorageResult<Project>;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateArtifactInput {
    pub project_id: ProjectId,
    pub kind: ArtifactKind,
    #[serde(default)]
    pub status: ArtifactStatus,
    pub title: String,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub content_md: String,
    #[serde(default = "default_artifact_mime_type")]
    pub mime_type: String,
    pub repo_path: Option<String>,
    pub external_url: Option<String>,
    pub entity_kind: Option<EntityKind>,
    pub entity_id: Option<String>,
    pub commit_sha: Option<String>,
    pub supersedes_artifact_id: Option<ArtifactId>,
}

fn default_artifact_mime_type() -> String {
    "text/markdown".into()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct UpdateArtifactPatch {
    pub title: Option<String>,
    pub summary: Option<String>,
    pub content_md: Option<String>,
    pub mime_type: Option<String>,
    pub status: Option<ArtifactStatus>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub repo_path: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub external_url: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub commit_sha: Option<Option<String>>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ArtifactFilter {
    pub kind: Option<ArtifactKind>,
    pub status: Option<ArtifactStatus>,
    pub entity_kind: Option<EntityKind>,
    pub entity_id: Option<String>,
    pub include_deleted: bool,
}

pub trait ArtifactStore: Send + Sync {
    fn create_artifact(
        &self,
        actor: &ActorContext,
        input: CreateArtifactInput,
    ) -> StorageResult<Artifact>;
    fn get_artifact(&self, id: &ArtifactId) -> StorageResult<Artifact>;
    fn get_artifact_by_num(&self, project_id: &ProjectId, num: u32) -> StorageResult<Artifact>;
    fn list_artifacts(
        &self,
        project_id: &ProjectId,
        filter: &ArtifactFilter,
    ) -> StorageResult<Vec<Artifact>>;
    fn update_artifact(
        &self,
        actor: &ActorContext,
        id: &ArtifactId,
        patch: UpdateArtifactPatch,
        expected_version: Option<i64>,
    ) -> StorageResult<Artifact>;
    fn delete_artifact(&self, actor: &ActorContext, id: &ArtifactId) -> StorageResult<()>;
    fn list_artifact_revisions(
        &self,
        artifact_id: &ArtifactId,
    ) -> StorageResult<Vec<ArtifactRevision>>;
}

/// Composed, object-safe canonical storage trait implemented by SQLite (Phase 1) and future Postgres.
pub trait Storage:
    ProjectStore
    + WorkStore
    + CapsuleStore
    + CollabStore
    + ArtifactStore
    + EventStore
    + SearchStore
    + AdminStore
    + IdentityStore
    + PartyStore
    + InboxStore
    + Send
    + Sync
    + 'static
{
}

impl<T> Storage for T where
    T: ProjectStore
        + WorkStore
        + CapsuleStore
        + CollabStore
        + ArtifactStore
        + EventStore
        + SearchStore
        + AdminStore
        + IdentityStore
        + PartyStore
        + InboxStore
        + Send
        + Sync
        + 'static
{
}
