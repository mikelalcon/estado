//! Phase 2 Storage sub-traits: `IdentityStore`, `PartyStore`, and `InboxStore`.

use crate::domain::{ActorContext, EntityKind, Principal};
use crate::error::StorageResult;
use crate::identity::{
    AgentRoleProfile, AgentTelemetry, CredentialKind, CredentialRecord, DeliveryMode,
    DeviceCodeRecord, DeviceCodeStatus, EntityParticipant, ExternalIdentity, InboxItem, InboxTier,
    InviteRecord, OAuthStateRecord, ParticipantRole, PasskeyCredential, PoolMode, PresenceState,
    ProjectAgent, ProjectMembership, ProjectRole, QuotaState, ServerRole,
    default_device_grant_kind,
};
use crate::ids::{MessageId, PrincipalId, ProjectId, TaskId, ThreadId};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateCredentialInput {
    pub principal_id: PrincipalId,
    pub owner_principal_id: Option<PrincipalId>,
    pub kind: CredentialKind,
    pub token_prefix: String,
    pub token_hash: Vec<u8>,
    pub name: String,
    pub scopes: Vec<String>,
    pub project_id: Option<ProjectId>,
    pub session_id: Option<String>,
    pub parent_session_id: Option<String>,
    #[serde(default)]
    pub parent_credential_id: Option<String>,
    #[serde(default)]
    pub policy_json: Option<serde_json::Value>,
    pub sliding_ttl_secs: i64,
    pub idle_expires_at_ms: i64,
    pub absolute_expires_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LinkExternalIdentityInput {
    pub principal_id: PrincipalId,
    pub provider: String,
    pub external_user_id: String,
    pub external_handle: Option<String>,
    pub email: Option<String>,
    pub verified: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateInviteInput {
    pub token_hash: Vec<u8>,
    pub server_role: ServerRole,
    pub project_id: Option<ProjectId>,
    pub project_role: Option<ProjectRole>,
    pub suggested_handle: Option<String>,
    pub email_hint: Option<String>,
    pub created_by: PrincipalId,
    pub expires_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateDeviceCodeInput {
    pub device_code_hash: Vec<u8>,
    pub user_code: String,
    pub client_name: String,
    pub scopes: Vec<String>,
    #[serde(default = "default_device_grant_kind")]
    pub grant_kind: String,
    #[serde(default)]
    pub action_hint: Option<String>,
    #[serde(default)]
    pub policy_json: Option<serde_json::Value>,
    pub interval_secs: i64,
    pub expires_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpsertProjectAgentInput {
    pub project_id: ProjectId,
    pub principal_id: PrincipalId,
    pub owner_principal_id: Option<PrincipalId>,
    pub tool: Option<String>,
    pub role_profile: AgentRoleProfile,
    pub pool_mode: PoolMode,
    pub max_concurrent_tasks: u32,
    pub min_quota_pct: Option<u8>,
    pub capabilities: Vec<String>,
    pub delivery_mode: DeliveryMode,
    pub session_id: Option<String>,
    pub worktree_path: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpsertTelemetryInput {
    pub principal_id: PrincipalId,
    pub project_id: ProjectId,
    pub presence_state: PresenceState,
    pub delivery_mode: DeliveryMode,
    pub short_term_pct: Option<u8>,
    pub short_term_resets_at_ms: Option<i64>,
    pub long_term_pct: Option<u8>,
    pub long_term_resets_at_ms: Option<i64>,
    pub quota_state: QuotaState,
    pub current_task_id: Option<TaskId>,
    pub approval_summary: Option<String>,
    pub approval_since_ms: Option<i64>,
    pub approval_source: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnqueueInboxInput {
    pub project_id: ProjectId,
    pub recipient_principal_id: PrincipalId,
    pub tier: InboxTier,
    pub kind: String,
    pub entity_kind: Option<EntityKind>,
    pub entity_id: Option<String>,
    pub thread_id: Option<ThreadId>,
    pub message_id: Option<MessageId>,
    pub payload: serde_json::Value,
    pub dedupe_key: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoordinatorTransferResult {
    pub previous_coordinator: Option<PrincipalId>,
    pub new_coordinator: ProjectAgent,
}

pub trait IdentityStore: Send + Sync {
    fn set_principal_server_role(
        &self,
        principal_id: &PrincipalId,
        role: ServerRole,
    ) -> StorageResult<()>;
    fn get_principal_server_role(&self, principal_id: &PrincipalId) -> StorageResult<ServerRole>;
    fn list_principals(&self, active_only: bool) -> StorageResult<Vec<Principal>>;
    fn set_principal_active(&self, principal_id: &PrincipalId, active: bool) -> StorageResult<()>;

    fn upsert_membership(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
        role: ProjectRole,
    ) -> StorageResult<ProjectMembership>;
    fn get_membership(
        &self,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
    ) -> StorageResult<Option<ProjectMembership>>;
    fn list_memberships(&self, project_id: &ProjectId) -> StorageResult<Vec<ProjectMembership>>;
    fn list_principal_memberships(
        &self,
        principal_id: &PrincipalId,
    ) -> StorageResult<Vec<ProjectMembership>>;
    fn remove_membership(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
    ) -> StorageResult<()>;

    fn link_external_identity(
        &self,
        input: LinkExternalIdentityInput,
    ) -> StorageResult<ExternalIdentity>;
    fn find_principal_by_external(
        &self,
        provider: &str,
        external_user_id: &str,
    ) -> StorageResult<Option<Principal>>;
    fn list_external_identities(
        &self,
        principal_id: &PrincipalId,
    ) -> StorageResult<Vec<ExternalIdentity>>;
    fn unlink_external_identity(
        &self,
        principal_id: &PrincipalId,
        external_identity_id: &str,
    ) -> StorageResult<bool>;

    fn insert_passkey(&self, cred: PasskeyCredential) -> StorageResult<()>;
    fn list_passkeys(&self, principal_id: &PrincipalId) -> StorageResult<Vec<PasskeyCredential>>;
    fn get_passkey(&self, credential_id: &[u8]) -> StorageResult<Option<PasskeyCredential>>;
    fn update_passkey_sign_count(
        &self,
        credential_id: &[u8],
        sign_count: u32,
        now_ms: i64,
    ) -> StorageResult<()>;
    fn delete_passkey(&self, credential_id: &[u8]) -> StorageResult<bool>;

    fn create_credential(&self, input: CreateCredentialInput) -> StorageResult<CredentialRecord>;
    fn get_credential(&self, credential_id: &str) -> StorageResult<Option<CredentialRecord>>;
    fn authenticate_token(
        &self,
        token_hash: &[u8],
        now_ms: i64,
    ) -> StorageResult<Option<(CredentialRecord, Principal, ServerRole)>>;
    fn touch_credential(
        &self,
        credential_id: &str,
        now_ms: i64,
        new_idle_expires_at_ms: i64,
    ) -> StorageResult<()>;
    fn list_credentials(
        &self,
        principal_id: &PrincipalId,
    ) -> StorageResult<Vec<CredentialRecord>>;
    fn revoke_credential(
        &self,
        credential_id: &str,
        revoked_by: &PrincipalId,
        now_ms: i64,
    ) -> StorageResult<Option<CredentialRecord>>;
    fn revoke_all_principal_credentials(
        &self,
        principal_id: &PrincipalId,
        revoked_by: &PrincipalId,
        now_ms: i64,
    ) -> StorageResult<usize>;
    fn count_active_child_credentials(
        &self,
        parent_credential_id: &str,
        now_ms: i64,
    ) -> StorageResult<u32>;
    fn revoke_child_credentials(
        &self,
        parent_credential_id: &str,
        revoked_by: &PrincipalId,
        now_ms: i64,
    ) -> StorageResult<Vec<String>>;
    fn revoke_project_agent_credentials(
        &self,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
        revoked_by: &PrincipalId,
        now_ms: i64,
    ) -> StorageResult<Vec<String>>;

    fn create_pairing_code(
        &self,
        code_hash: &[u8],
        principal_id: &PrincipalId,
        created_by_cred_id: &str,
        device_name: Option<String>,
        expires_at_ms: i64,
    ) -> StorageResult<()>;
    fn consume_pairing_code(
        &self,
        code_hash: &[u8],
        now_ms: i64,
    ) -> StorageResult<Option<(PrincipalId, Option<String>)>>;

    fn create_invite(&self, input: CreateInviteInput) -> StorageResult<InviteRecord>;
    fn get_invite_by_id(&self, invite_id: &str) -> StorageResult<Option<InviteRecord>>;
    fn get_invite_by_hash(
        &self,
        token_hash: &[u8],
        now_ms: i64,
    ) -> StorageResult<Option<InviteRecord>>;
    fn consume_invite(
        &self,
        invite_id: &str,
        consumed_by: &PrincipalId,
        now_ms: i64,
    ) -> StorageResult<InviteRecord>;

    fn create_device_code(&self, input: CreateDeviceCodeInput) -> StorageResult<DeviceCodeRecord>;
    fn get_device_code_by_user_code(&self, user_code: &str)
    -> StorageResult<Option<DeviceCodeRecord>>;
    fn update_device_code_policy(
        &self,
        user_code: &str,
        policy_json: Option<serde_json::Value>,
    ) -> StorageResult<()>;
    fn decide_device_code(
        &self,
        user_code: &str,
        principal_id: &PrincipalId,
        approve: bool,
        now_ms: i64,
    ) -> StorageResult<Option<DeviceCodeRecord>>;
    fn poll_device_code(
        &self,
        device_code_hash: &[u8],
        now_ms: i64,
    ) -> StorageResult<Option<(DeviceCodeRecord, DeviceCodeStatus)>>;
    fn consume_approved_device_code(
        &self,
        device_code_hash: &[u8],
        now_ms: i64,
    ) -> StorageResult<Option<DeviceCodeRecord>>;

    fn create_oauth_state(
        &self,
        state_hash: &[u8],
        record: OAuthStateRecord,
    ) -> StorageResult<()>;
    fn consume_oauth_state(
        &self,
        state_hash: &[u8],
        now_ms: i64,
    ) -> StorageResult<Option<OAuthStateRecord>>;
}

pub trait PartyStore: Send + Sync {
    fn upsert_project_agent(
        &self,
        actor: &ActorContext,
        input: UpsertProjectAgentInput,
    ) -> StorageResult<ProjectAgent>;
    fn get_project_agent(
        &self,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
    ) -> StorageResult<Option<ProjectAgent>>;
    fn find_project_agent_by_session(
        &self,
        project_id: &ProjectId,
        owner_principal_id: &PrincipalId,
        session_id: &str,
    ) -> StorageResult<Option<ProjectAgent>>;
    fn list_project_agents(
        &self,
        project_id: &ProjectId,
        active_only: bool,
    ) -> StorageResult<Vec<ProjectAgent>>;
    fn list_all_active_agent_handles(&self) -> StorageResult<Vec<String>>;
    fn set_project_agent_pool(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
        pool_mode: PoolMode,
        max_concurrent_tasks: Option<u32>,
        min_quota_pct: Option<Option<u8>>,
    ) -> StorageResult<ProjectAgent>;
    fn set_project_agent_role(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
        role_profile: AgentRoleProfile,
    ) -> StorageResult<ProjectAgent>;
    fn leave_project_agent(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
    ) -> StorageResult<()>;

    fn set_project_coordinator(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        new_coordinator_id: &PrincipalId,
        handoff_note: Option<String>,
    ) -> StorageResult<CoordinatorTransferResult>;
    fn get_project_coordinator(
        &self,
        project_id: &ProjectId,
    ) -> StorageResult<Option<ProjectAgent>>;

    fn upsert_telemetry(&self, input: UpsertTelemetryInput) -> StorageResult<AgentTelemetry>;
    fn list_telemetry(&self, project_id: &ProjectId) -> StorageResult<Vec<AgentTelemetry>>;
    /// Mark all non-offline `agent_telemetry` rows offline (used on server startup so
    /// pre-restart presence never leaks into a fresh server process).
    fn reset_all_presence_offline(&self) -> StorageResult<usize> {
        Ok(0)
    }

    fn add_entity_participant(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        entity_kind: EntityKind,
        entity_id: &str,
        principal_id: &PrincipalId,
        role: ParticipantRole,
    ) -> StorageResult<EntityParticipant>;
    fn list_entity_participants(
        &self,
        project_id: &ProjectId,
        entity_kind: EntityKind,
        entity_id: &str,
    ) -> StorageResult<Vec<EntityParticipant>>;

    fn get_project_patrol_state(&self, project_id: &ProjectId) -> StorageResult<(i64, Option<i64>)>;
    fn record_project_patrol(
        &self,
        project_id: &ProjectId,
        patrol_seq: i64,
        now_ms: i64,
    ) -> StorageResult<()>;
}

pub trait InboxStore: Send + Sync {
    fn enqueue_inbox_item(&self, input: EnqueueInboxInput) -> StorageResult<Option<InboxItem>>;
    fn list_inbox_items(
        &self,
        recipient_principal_id: &PrincipalId,
        project_id: Option<&ProjectId>,
        tier: Option<InboxTier>,
        include_acked: bool,
        limit: usize,
    ) -> StorageResult<Vec<InboxItem>>;
    fn mark_inbox_delivered(&self, item_ids: &[String], now_ms: i64) -> StorageResult<()>;
    fn ack_inbox_item(
        &self,
        recipient_principal_id: &PrincipalId,
        item_id: &str,
        now_ms: i64,
    ) -> StorageResult<bool>;
    fn ack_all_inbox(
        &self,
        recipient_principal_id: &PrincipalId,
        project_id: Option<&ProjectId>,
        tier: Option<InboxTier>,
        now_ms: i64,
    ) -> StorageResult<usize>;
    fn cancel_inbox_by_dedupe(
        &self,
        recipient_principal_id: &PrincipalId,
        dedupe_key: &str,
        now_ms: i64,
    ) -> StorageResult<usize>;
}
