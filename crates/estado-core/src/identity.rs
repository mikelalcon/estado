//! Phase 2 Identity, RBAC, BYOA Party, Telemetry, and Calm 3-Tier Inbox domain types.

use crate::domain::EntityKind;
use crate::error::{StorageError, StorageResult};
use crate::ids::{MessageId, PrincipalId, ProjectId, TaskId, ThreadId};
use serde::{Deserialize, Serialize};
use std::str::FromStr;

const RESERVED_HANDLES: &[&str] = &[
    "bot",
    "system",
    "all",
    "humans",
    "agents",
    "coordinator",
    "reviewers",
    "local",
];

/// Validate a human canonical handle (`^[a-z][a-z0-9_-]{0,31}$`, excluding reserved words).
pub fn validate_human_handle(raw: &str) -> StorageResult<String> {
    let h = raw.trim().trim_start_matches('@').to_ascii_lowercase();
    if h.is_empty() || h.len() > 32 {
        return Err(StorageError::Validation(format!(
            "invalid handle {raw:?}: must be 1..=32 chars"
        )));
    }
    let bytes = h.as_bytes();
    if !bytes[0].is_ascii_lowercase() {
        return Err(StorageError::Validation(format!(
            "invalid handle {raw:?}: must start with a-z"
        )));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
    {
        return Err(StorageError::Validation(format!(
            "invalid handle {raw:?}: only a-z, 0-9, _ and - allowed"
        )));
    }
    if RESERVED_HANDLES.contains(&h.as_str()) {
        return Err(StorageError::Validation(format!(
            "handle {h:?} is reserved"
        )));
    }
    Ok(h)
}

/// Validate an agent slug segment (no `/`, `^[a-z][a-z0-9_-]{0,31}$`).
pub fn validate_agent_slug(raw: &str) -> StorageResult<String> {
    let s = raw.trim().to_ascii_lowercase();
    if s.is_empty() || s.len() > 32 || s.contains('/') {
        return Err(StorageError::Validation(format!(
            "invalid agent slug {raw:?}: must be 1..=32 chars without '/'"
        )));
    }
    let bytes = s.as_bytes();
    if !bytes[0].is_ascii_lowercase()
        || !bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
    {
        return Err(StorageError::Validation(format!(
            "invalid agent slug {raw:?}: must match [a-z][a-z0-9_-]*"
        )));
    }
    Ok(s)
}

/// Format a personal BYOA agent handle strictly inside the owner's namespace: `<owner>/<slug>`.
pub fn format_byoa_handle(owner_handle: &str, slug: &str) -> StorageResult<String> {
    let owner = validate_human_handle(owner_handle)?;
    let slug = validate_agent_slug(slug)?;
    Ok(format!("{owner}/{slug}"))
}

/// Format a shared service bot handle (`bot/<slug>`).
pub fn format_bot_handle(slug: &str) -> StorageResult<String> {
    let slug = validate_agent_slug(slug)?;
    Ok(format!("bot/{slug}"))
}

/// Smart shorthand resolution across a set of candidate canonical handles (e.g. `@agy-owl` -> `maya/agy-owl`).
pub fn resolve_handle_shorthand(
    query: &str,
    candidates: &[String],
) -> Result<String, String> {
    let q = query.trim().trim_start_matches('@').to_ascii_lowercase();
    if q.is_empty() {
        return Err("empty handle query".into());
    }
    // 1. Exact canonical match
    if let Some(exact) = candidates.iter().find(|c| *c == &q) {
        return Ok(exact.clone());
    }
    // 2. Unambiguous agent suffix match (`agy-owl` -> `maya/agy-owl`)
    let suffix_matches: Vec<&String> = candidates
        .iter()
        .filter(|c| c.split_once('/').is_some_and(|(_, slug)| slug == q))
        .collect();
    if suffix_matches.len() == 1 {
        return Ok(suffix_matches[0].clone());
    }
    if suffix_matches.len() > 1 {
        return Err(format!(
            "ambiguous handle @{q}; matches: {}",
            suffix_matches
                .iter()
                .map(|m| format!("@{m}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    // 3. Unambiguous `<owner>/<tool>` or `<tool>` prefix match (`maya/codex` -> `maya/codex-fox`)
    let prefix_matches: Vec<&String> = candidates
        .iter()
        .filter(|c| {
            if q.contains('/') {
                c.starts_with(&format!("{q}-"))
            } else {
                c.split_once('/')
                    .is_some_and(|(_, slug)| slug.starts_with(&format!("{q}-")))
            }
        })
        .collect();
    if prefix_matches.len() == 1 {
        return Ok(prefix_matches[0].clone());
    }
    if prefix_matches.len() > 1 {
        return Err(format!(
            "ambiguous handle @{q}; matches: {}",
            prefix_matches
                .iter()
                .map(|m| format!("@{m}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    Err(format!("unknown handle @{q}"))
}

// ---------------------------------------------------------------------------
// Roles & Enums
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerRole {
    Admin,
    #[default]
    User,
}

impl ServerRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::User => "user",
        }
    }
}

impl FromStr for ServerRole {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "admin" => Ok(Self::Admin),
            "user" => Ok(Self::User),
            _ => Err(format!("invalid server role: {s:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectRole {
    ProjectAdmin,
    Member,
    Viewer,
}

impl ProjectRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ProjectAdmin => "project_admin",
            Self::Member => "member",
            Self::Viewer => "viewer",
        }
    }

    pub fn rank(self) -> u8 {
        match self {
            Self::ProjectAdmin => 3,
            Self::Member => 2,
            Self::Viewer => 1,
        }
    }
}

impl FromStr for ProjectRole {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "project_admin" => Ok(Self::ProjectAdmin),
            "member" => Ok(Self::Member),
            "viewer" => Ok(Self::Viewer),
            _ => Err(format!("invalid project role: {s:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRoleProfile {
    Coordinator,
    #[default]
    Worker,
    Reviewer,
    Analyst,
    Generalist,
}

impl AgentRoleProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Coordinator => "coordinator",
            Self::Worker => "worker",
            Self::Reviewer => "reviewer",
            Self::Analyst => "analyst",
            Self::Generalist => "generalist",
        }
    }
}

impl FromStr for AgentRoleProfile {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "coordinator" => Ok(Self::Coordinator),
            "worker" => Ok(Self::Worker),
            "reviewer" => Ok(Self::Reviewer),
            "analyst" => Ok(Self::Analyst),
            "generalist" => Ok(Self::Generalist),
            _ => Err(format!("invalid agent role profile: {s:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PoolMode {
    Manual,
    #[default]
    OwnerPool,
    SharedPool,
}

impl PoolMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::OwnerPool => "owner_pool",
            Self::SharedPool => "shared_pool",
        }
    }
}

impl FromStr for PoolMode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "manual" => Ok(Self::Manual),
            "owner_pool" => Ok(Self::OwnerPool),
            "shared_pool" => Ok(Self::SharedPool),
            _ => Err(format!("invalid pool mode: {s:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    #[default]
    Push,
    Cron,
    Runner,
    PullOnly,
}

impl DeliveryMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Push => "push",
            Self::Cron => "cron",
            Self::Runner => "runner",
            Self::PullOnly => "pull_only",
        }
    }
}

impl FromStr for DeliveryMode {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "push" => Ok(Self::Push),
            "cron" => Ok(Self::Cron),
            "runner" => Ok(Self::Runner),
            "pull_only" => Ok(Self::PullOnly),
            _ => Err(format!("invalid delivery mode: {s:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PresenceState {
    Listening,
    Active,
    AwaitingApproval,
    PullOnly,
    #[default]
    Offline,
}

impl PresenceState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Listening => "listening",
            Self::Active => "active",
            Self::AwaitingApproval => "awaiting_approval",
            Self::PullOnly => "pull_only",
            Self::Offline => "offline",
        }
    }
}

impl FromStr for PresenceState {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "listening" => Ok(Self::Listening),
            "active" => Ok(Self::Active),
            "awaiting_approval" => Ok(Self::AwaitingApproval),
            "pull_only" => Ok(Self::PullOnly),
            "offline" => Ok(Self::Offline),
            _ => Err(format!("invalid presence state: {s:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaState {
    Ok,
    Low,
    Exhausted,
    #[default]
    Unknown,
}

impl QuotaState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Low => "low",
            Self::Exhausted => "exhausted",
            Self::Unknown => "unknown",
        }
    }

    pub fn derive(short_term: Option<u8>, long_term: Option<u8>) -> Self {
        if short_term.is_some_and(|p| p <= 5) || long_term.is_some_and(|p| p <= 2) {
            Self::Exhausted
        } else if short_term.is_some_and(|p| p <= 20) || long_term.is_some_and(|p| p <= 10) {
            Self::Low
        } else if short_term.is_some() || long_term.is_some() {
            Self::Ok
        } else {
            Self::Unknown
        }
    }
}

impl FromStr for QuotaState {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "ok" => Ok(Self::Ok),
            "low" => Ok(Self::Low),
            "exhausted" => Ok(Self::Exhausted),
            "unknown" => Ok(Self::Unknown),
            _ => Err(format!("invalid quota state: {s:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    LocalAuto,
    WebSession,
    UserDevice,
    AgentSpawner,
    AgentSession,
    AgentPat,
    SubagentRo,
}

impl CredentialKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LocalAuto => "local_auto",
            Self::WebSession => "web_session",
            Self::UserDevice => "user_device",
            Self::AgentSpawner => "agent_spawner",
            Self::AgentSession => "agent_session",
            Self::AgentPat => "agent_pat",
            Self::SubagentRo => "subagent_ro",
        }
    }

    pub fn is_spawner_token(self) -> bool {
        matches!(self, Self::AgentSpawner)
    }

    pub fn is_human_token(self) -> bool {
        matches!(self, Self::LocalAuto | Self::WebSession | Self::UserDevice)
    }

    pub fn is_agent_token(self) -> bool {
        matches!(self, Self::AgentSession | Self::AgentPat | Self::SubagentRo)
    }
}

impl FromStr for CredentialKind {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "local_auto" => Ok(Self::LocalAuto),
            "web_session" => Ok(Self::WebSession),
            "user_device" => Ok(Self::UserDevice),
            "agent_spawner" => Ok(Self::AgentSpawner),
            "agent_session" => Ok(Self::AgentSession),
            "agent_pat" => Ok(Self::AgentPat),
            "subagent_ro" => Ok(Self::SubagentRo),
            _ => Err(format!("invalid credential kind: {s:?}")),
        }
    }
}

fn default_spawner_allowed_roles() -> Vec<AgentRoleProfile> {
    vec![
        AgentRoleProfile::Worker,
        AgentRoleProfile::Coordinator,
        AgentRoleProfile::Reviewer,
        AgentRoleProfile::Analyst,
        AgentRoleProfile::Generalist,
    ]
}

fn default_spawner_allowed_pools() -> Vec<PoolMode> {
    vec![PoolMode::OwnerPool, PoolMode::Manual]
}

fn default_spawner_max_ttl() -> i64 {
    43_200
}

fn default_spawner_max_active() -> u32 {
    10
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnerPolicy {
    #[serde(default = "default_spawner_allowed_roles")]
    pub allowed_roles: Vec<AgentRoleProfile>,
    #[serde(default = "default_spawner_allowed_pools")]
    pub allowed_pools: Vec<PoolMode>,
    #[serde(default = "default_spawner_max_ttl")]
    pub max_session_ttl_secs: i64,
    #[serde(default = "default_spawner_max_active")]
    pub max_active_sessions: u32,
}

impl Default for SpawnerPolicy {
    fn default() -> Self {
        Self {
            allowed_roles: default_spawner_allowed_roles(),
            allowed_pools: default_spawner_allowed_pools(),
            max_session_ttl_secs: default_spawner_max_ttl(),
            max_active_sessions: default_spawner_max_active(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InboxTier {
    Blocking,
    ReadyFyi,
    Background,
}

impl InboxTier {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocking => "blocking",
            Self::ReadyFyi => "ready_fyi",
            Self::Background => "background",
        }
    }
}

impl FromStr for InboxTier {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "blocking" => Ok(Self::Blocking),
            "ready_fyi" => Ok(Self::ReadyFyi),
            "background" => Ok(Self::Background),
            _ => Err(format!("invalid inbox tier: {s:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantRole {
    Assignee,
    Reviewer,
    Approver,
    Watcher,
}

impl ParticipantRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Assignee => "assignee",
            Self::Reviewer => "reviewer",
            Self::Approver => "approver",
            Self::Watcher => "watcher",
        }
    }
}

impl FromStr for ParticipantRole {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "assignee" => Ok(Self::Assignee),
            "reviewer" => Ok(Self::Reviewer),
            "approver" => Ok(Self::Approver),
            "watcher" => Ok(Self::Watcher),
            _ => Err(format!("invalid participant role: {s:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceCodeStatus {
    Pending,
    Approved,
    Denied,
    Consumed,
    Expired,
}

impl DeviceCodeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Approved => "approved",
            Self::Denied => "denied",
            Self::Consumed => "consumed",
            Self::Expired => "expired",
        }
    }
}

impl FromStr for DeviceCodeStatus {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "approved" => Ok(Self::Approved),
            "denied" => Ok(Self::Denied),
            "consumed" => Ok(Self::Consumed),
            "expired" => Ok(Self::Expired),
            _ => Err(format!("invalid device code status: {s:?}")),
        }
    }
}

// ---------------------------------------------------------------------------
// Domain Records
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectMembership {
    pub project_id: ProjectId,
    pub principal_id: PrincipalId,
    pub role: ProjectRole,
    pub added_by: Option<PrincipalId>,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectAgent {
    pub project_id: ProjectId,
    pub principal_id: PrincipalId,
    pub handle: String,
    pub display_name: String,
    pub owner_principal_id: Option<PrincipalId>,
    pub tool: Option<String>,
    pub role_profile: AgentRoleProfile,
    pub is_coordinator: bool,
    pub pool_mode: PoolMode,
    pub max_concurrent_tasks: u32,
    pub min_quota_pct: Option<u8>,
    pub capabilities: Vec<String>,
    pub delivery_mode: DeliveryMode,
    pub session_id: Option<String>,
    pub worktree_path: Option<String>,
    pub active: bool,
    pub joined_at_ms: i64,
    pub left_at_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalIdentity {
    pub id: String,
    pub principal_id: PrincipalId,
    pub provider: String,
    pub external_user_id: String,
    pub external_handle: Option<String>,
    pub email: Option<String>,
    pub verified: bool,
    pub linked_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasskeyCredential {
    pub credential_id: Vec<u8>,
    pub principal_id: PrincipalId,
    pub name: String,
    pub passkey_json: String,
    pub sign_count: u32,
    pub created_at_ms: i64,
    pub last_used_at_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CredentialRecord {
    pub id: String,
    pub principal_id: PrincipalId,
    pub owner_principal_id: Option<PrincipalId>,
    pub kind: CredentialKind,
    pub token_prefix: String,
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
    pub last_used_at_ms: Option<i64>,
    pub revoked_at_ms: Option<i64>,
    pub revoked_by: Option<PrincipalId>,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteRecord {
    pub id: String,
    pub server_role: ServerRole,
    pub project_id: Option<ProjectId>,
    pub project_role: Option<ProjectRole>,
    pub suggested_handle: Option<String>,
    pub email_hint: Option<String>,
    pub created_by: PrincipalId,
    pub expires_at_ms: i64,
    pub consumed_at_ms: Option<i64>,
    pub consumed_by: Option<PrincipalId>,
    pub created_at_ms: i64,
}

pub fn default_device_grant_kind() -> String {
    "user_device".to_string()
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceCodeRecord {
    pub user_code: String,
    pub client_name: String,
    pub scopes: Vec<String>,
    #[serde(default = "default_device_grant_kind")]
    pub grant_kind: String,
    #[serde(default)]
    pub action_hint: Option<String>,
    #[serde(default)]
    pub policy_json: Option<serde_json::Value>,
    pub status: DeviceCodeStatus,
    pub principal_id: Option<PrincipalId>,
    pub interval_secs: i64,
    pub last_polled_at_ms: Option<i64>,
    pub expires_at_ms: i64,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthStateRecord {
    pub provider: String,
    pub pkce_verifier: String,
    pub nonce: Option<String>,
    pub invite_id: Option<String>,
    pub link_principal_id: Option<PrincipalId>,
    pub redirect_to: Option<String>,
    pub expires_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityParticipant {
    pub project_id: ProjectId,
    pub entity_kind: EntityKind,
    pub entity_id: String,
    pub principal_id: PrincipalId,
    pub role: ParticipantRole,
    pub added_by: Option<PrincipalId>,
    pub created_at_ms: i64,
}

/// Max age (ms) before a `Listening` agent without SSE/heartbeat refresh is treated as offline.
/// Live SSE streams refresh presence every 30s, so 90s equals 3 missed refreshes.
pub const TELEMETRY_LISTENING_STALE_MS: i64 = 90_000;
/// Max age (ms) before an `Active` or `AwaitingApproval` agent without updates is treated as offline.
pub const TELEMETRY_ACTIVE_STALE_MS: i64 = 180_000;
/// Max age (ms) before a `PullOnly` agent without heartbeats is treated as offline.
pub const TELEMETRY_PULL_ONLY_STALE_MS: i64 = 300_000;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentTelemetry {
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
    pub last_heartbeat_at_ms: i64,
    pub updated_at_ms: i64,
}

impl AgentTelemetry {
    /// Returns `true` when a non-offline presence record has missed heartbeats beyond its TTL.
    pub fn is_stale(&self, now_ms: i64) -> bool {
        let last_seen = self.last_heartbeat_at_ms.max(self.updated_at_ms);
        let age_ms = now_ms.saturating_sub(last_seen);
        match self.presence_state {
            PresenceState::Offline => false,
            PresenceState::Listening => age_ms > TELEMETRY_LISTENING_STALE_MS,
            PresenceState::Active | PresenceState::AwaitingApproval => {
                age_ms > TELEMETRY_ACTIVE_STALE_MS
            }
            PresenceState::PullOnly => age_ms > TELEMETRY_PULL_ONLY_STALE_MS,
        }
    }

    /// Downgrades stale non-offline telemetry to `PresenceState::Offline` (and clears stale approval metadata).
    pub fn effective(mut self, now_ms: i64) -> Self {
        if self.is_stale(now_ms) {
            self.presence_state = PresenceState::Offline;
            self.approval_summary = None;
            self.approval_since_ms = None;
            self.approval_source = None;
        }
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboxItem {
    pub id: String,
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
    pub created_at_ms: i64,
    pub delivered_at_ms: Option<i64>,
    pub read_at_ms: Option<i64>,
    pub acked_at_ms: Option<i64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handle_validation_and_namespace_rules() {
        assert_eq!(validate_human_handle("@Maya").unwrap(), "maya");
        assert!(validate_human_handle("bot").is_err());
        assert!(validate_human_handle("1bad").is_err());
        assert!(validate_agent_slug("john/fox").is_err());
        assert_eq!(
            format_byoa_handle("maya", "agy-owl").unwrap(),
            "maya/agy-owl"
        );
        assert_eq!(format_bot_handle("ci").unwrap(), "bot/ci");
    }

    #[test]
    fn shorthand_resolution_handles_exact_suffix_prefix_and_ambiguity() {
        let roster = vec![
            "maya".into(),
            "maya/agy-owl".into(),
            "maya/codex-fox".into(),
            "john/codex-bear".into(),
        ];
        assert_eq!(resolve_handle_shorthand("@maya", &roster).unwrap(), "maya");
        assert_eq!(
            resolve_handle_shorthand("@agy-owl", &roster).unwrap(),
            "maya/agy-owl"
        );
        assert_eq!(
            resolve_handle_shorthand("@maya/codex", &roster).unwrap(),
            "maya/codex-fox"
        );
        // `@codex` matches both maya/codex-fox and john/codex-bear -> ambiguous
        assert!(resolve_handle_shorthand("@codex", &roster).is_err());
    }

    #[test]
    fn quota_state_derivation() {
        assert_eq!(QuotaState::derive(Some(80), Some(60)), QuotaState::Ok);
        assert_eq!(QuotaState::derive(Some(18), Some(60)), QuotaState::Low);
        assert_eq!(QuotaState::derive(Some(4), Some(60)), QuotaState::Exhausted);
        assert_eq!(QuotaState::derive(None, None), QuotaState::Unknown);
    }

    #[test]
    fn stale_telemetry_downgrades_to_offline() {
        let base = AgentTelemetry {
            principal_id: PrincipalId::new(),
            project_id: ProjectId::new(),
            presence_state: PresenceState::Listening,
            delivery_mode: DeliveryMode::Push,
            short_term_pct: Some(70),
            short_term_resets_at_ms: None,
            long_term_pct: None,
            long_term_resets_at_ms: None,
            quota_state: QuotaState::Ok,
            current_task_id: None,
            approval_summary: None,
            approval_since_ms: None,
            approval_source: None,
            last_heartbeat_at_ms: 1_000_000,
            updated_at_ms: 1_000_000,
        };
        assert!(!base.is_stale(1_000_000 + TELEMETRY_LISTENING_STALE_MS));
        assert!(base.is_stale(1_000_000 + TELEMETRY_LISTENING_STALE_MS + 1));

        let downgraded = base
            .clone()
            .effective(1_000_000 + TELEMETRY_LISTENING_STALE_MS + 1);
        assert_eq!(downgraded.presence_state, PresenceState::Offline);
        assert_eq!(downgraded.short_term_pct, Some(70));
    }
}
