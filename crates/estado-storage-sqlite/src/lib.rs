//! SQLite WAL + FTS5 implementation of `estado_core::storage::Storage`.

mod artifact_store;
mod collab_store;
pub mod event_hub;
mod helpers;
mod identity_store;
mod inbox_store;
mod party_store;
pub mod pool;
mod project_store;
pub mod search_admin;
mod work_store;

use crate::event_hub::EventHub;
use crate::pool::SqlitePool;
use estado_core::error::StorageResult;
use std::path::Path;
use std::sync::Arc;

pub(crate) struct SqliteInner {
    pub(crate) pool: SqlitePool,
    pub(crate) hub: EventHub,
}

/// Thread-safe, cheaply cloneable SQLite WAL + FTS5 storage backend.
#[derive(Clone)]
pub struct SqliteStorage {
    pub(crate) inner: Arc<SqliteInner>,
}

impl SqliteStorage {
    /// Open or create a SQLite WAL database at `path`, applying embedded migrations.
    pub fn open(path: &Path) -> StorageResult<Self> {
        Self::open_with_readers(path, 4)
    }

    pub fn open_with_readers(path: &Path, read_pool_size: usize) -> StorageResult<Self> {
        let pool = match SqlitePool::open(path, read_pool_size) {
            Ok(pool) => pool,
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    read_pool_size,
                    error = %err,
                    "failed to open sqlite storage"
                );
                return Err(err);
            }
        };
        Ok(Self {
            inner: Arc::new(SqliteInner {
                pool,
                hub: EventHub::new(),
            }),
        })
    }

    pub fn db_path(&self) -> &Path {
        self.inner.pool.path()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use estado_core::domain::{
        ActorContext, CodeMode, InboundTrustPolicy, PrincipalKind, TaskSize,
    };
    use estado_core::storage::{
        CreateProjectInput, CreateTaskInput, EnsurePrincipalInput, EventStore, ProjectStore,
        Storage, WorkStore, conformance,
    };
    use std::time::Duration;

    #[test]
    fn sqlite_passes_full_storage_conformance_suite() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("estado.db");
        let backup = dir.path().join("backup.db");
        let store: Arc<dyn Storage> = Arc::new(SqliteStorage::open(&db).unwrap());
        conformance::run_all(store, &backup);
    }

    #[test]
    fn sql_check_constraints_enforce_pct_and_hierarchy_invariants() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("estado.db");
        let store = SqliteStorage::open(&db).unwrap();
        let owner = store
            .ensure_principal(EnsurePrincipalInput {
                kind: PrincipalKind::Human,
                handle: "maya".into(),
                display_name: "Maya".into(),
                owner_principal_id: None,
                color: None,
            })
            .unwrap();
        let actor = ActorContext::human(owner.id);
        let proj = store
            .create_project(
                &actor,
                CreateProjectInput {
                    slug: "checks".into(),
                    name: "Checks".into(),
                    description: String::new(),
                    root_path: None,
                    git_remote: None,
                    code_mode: CodeMode::LocalGit,
                    inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
                },
            )
            .unwrap();
        let task = store
            .create_task(
                &actor,
                CreateTaskInput {
                    project_id: proj.id,
                    epic_id: None,
                    milestone_id: None,
                    title: "Invariant test".into(),
                    description: String::new(),
                    priority: 2,
                    size: TaskSize::M,
                    area_tags: vec![],
                    assignee_principal_id: None,
                },
            )
            .unwrap();

        // Direct SQL attempting pct=100 while in_progress MUST fail CHECK constraint
        let err = store.inner.pool.write_tx(|tx| {
            tx.execute(
                "UPDATE tasks SET status = 'in_progress', pct = 100 WHERE id = ?1",
                [&task.id.0],
            )
            .map_err(pool::map_sql_err)?;
            Ok(())
        });
        assert!(
            err.is_err(),
            "SQLite CHECK constraint must reject open task with pct=100"
        );
    }

    #[test]
    fn cross_process_wal_write_wakes_separate_storage_handle() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("shared.db");
        let s1 = SqliteStorage::open(&db).unwrap();
        let s2 = SqliteStorage::open(&db).unwrap();

        let owner = s1
            .ensure_principal(EnsurePrincipalInput {
                kind: PrincipalKind::Human,
                handle: "maya".into(),
                display_name: "Maya".into(),
                owner_principal_id: None,
                color: None,
            })
            .unwrap();
        let actor = ActorContext::human(owner.id);
        let proj = s1
            .create_project(
                &actor,
                CreateProjectInput {
                    slug: "wal-wake".into(),
                    name: "WAL Wake".into(),
                    description: String::new(),
                    root_path: None,
                    git_remote: None,
                    code_mode: CodeMode::LocalGit,
                    inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
                },
            )
            .unwrap();

        // Subscribe on s2 (different EventHub instance, simulating another CLI process)
        let mut stream = s2.subscribe(&proj.id, 1).unwrap();
        let pid = proj.id.clone();
        let a = actor.clone();
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            s1.create_task(
                &a,
                CreateTaskInput {
                    project_id: pid,
                    epic_id: None,
                    milestone_id: None,
                    title: "Cross-process task".into(),
                    description: String::new(),
                    priority: 1,
                    size: TaskSize::S,
                    area_tags: vec![],
                    assignee_principal_id: None,
                },
            )
            .unwrap();
        });

        let ev = stream
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        h.join().unwrap();
        assert_eq!(ev.seq, 2);
        assert_eq!(ev.kind, "task.created");
    }

    #[test]
    fn phase2_identity_party_telemetry_and_inbox_invariants() {
        use estado_core::clock;
        use estado_core::identity::{
            AgentRoleProfile, CredentialKind, DeliveryMode, DeviceCodeStatus, InboxTier, PoolMode,
            PresenceState, ProjectRole, QuotaState, ServerRole,
        };
        use estado_core::storage::{
            CreateCredentialInput, CreateDeviceCodeInput, CreateInviteInput, EnqueueInboxInput,
            IdentityStore, InboxStore, LinkExternalIdentityInput, PartyStore,
            UpsertProjectAgentInput, UpsertTelemetryInput,
        };

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("p2.db");
        let store = SqliteStorage::open(&db).unwrap();
        let now = clock::now_ms();

        // 1. Principals, server roles, memberships, external identities
        let maya = store
            .ensure_principal(EnsurePrincipalInput {
                kind: PrincipalKind::Human,
                handle: "maya".into(),
                display_name: "Maya".into(),
                owner_principal_id: None,
                color: None,
            })
            .unwrap();
        store
            .set_principal_server_role(&maya.id, ServerRole::Admin)
            .unwrap();
        assert_eq!(
            store.get_principal_server_role(&maya.id).unwrap(),
            ServerRole::Admin
        );

        store
            .link_external_identity(LinkExternalIdentityInput {
                principal_id: maya.id.clone(),
                provider: "github".into(),
                external_user_id: "gh-123".into(),
                external_handle: Some("maya".into()),
                email: Some("maya@example.com".into()),
                verified: true,
            })
            .unwrap();
        // Same-principal re-link updates idempotently; duplicate (provider, external_user_id) for another principal must fail
        store
            .link_external_identity(LinkExternalIdentityInput {
                principal_id: maya.id.clone(),
                provider: "github".into(),
                external_user_id: "gh-123".into(),
                external_handle: None,
                email: None,
                verified: true,
            })
            .unwrap();
        let other = store
            .ensure_principal(EnsurePrincipalInput {
                kind: PrincipalKind::Human,
                handle: "other-user".into(),
                display_name: "Other".into(),
                owner_principal_id: None,
                color: None,
            })
            .unwrap();
        assert!(
            store
                .link_external_identity(LinkExternalIdentityInput {
                    principal_id: other.id,
                    provider: "github".into(),
                    external_user_id: "gh-123".into(),
                    external_handle: None,
                    email: None,
                    verified: true,
                })
                .is_err()
        );
        assert_eq!(
            store
                .find_principal_by_external("github", "gh-123")
                .unwrap()
                .unwrap()
                .id,
            maya.id
        );

        let actor = ActorContext::human(maya.id.clone());
        let proj = store
            .create_project(
                &actor,
                CreateProjectInput {
                    slug: "p2".into(),
                    name: "Phase 2".into(),
                    description: String::new(),
                    root_path: None,
                    git_remote: None,
                    code_mode: CodeMode::LocalGit,
                    inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
                },
            )
            .unwrap();
        store
            .upsert_membership(&actor, &proj.id, &maya.id, ProjectRole::ProjectAdmin)
            .unwrap();
        assert_eq!(
            store
                .get_membership(&proj.id, &maya.id)
                .unwrap()
                .unwrap()
                .role,
            ProjectRole::ProjectAdmin
        );

        // 2. Credentials, pairing codes, invites, device codes (atomic single-use)
        let cred = store
            .create_credential(CreateCredentialInput {
                principal_id: maya.id.clone(),
                owner_principal_id: None,
                kind: CredentialKind::UserDevice,
                token_prefix: "est_u_test1234".into(),
                token_hash: vec![1, 2, 3, 4],
                name: "laptop".into(),
                scopes: vec!["project:read".into(), "project:write".into()],
                project_id: None,
                session_id: None,
                parent_session_id: None,
                parent_credential_id: None,
                policy_json: None,
                sliding_ttl_secs: 3600,
                idle_expires_at_ms: now + 3_600_000,
                absolute_expires_at_ms: now + 86_400_000,
            })
            .unwrap();
        assert!(
            store
                .authenticate_token(&[1, 2, 3, 4], now)
                .unwrap()
                .is_some()
        );

        store
            .create_pairing_code(
                b"pairhash",
                &maya.id,
                &cred.id,
                Some("Pixel".into()),
                now + 300_000,
            )
            .unwrap();
        let consumed = store.consume_pairing_code(b"pairhash", now).unwrap();
        assert_eq!(consumed, Some((maya.id.clone(), Some("Pixel".into()))));
        // Second consume must return None (single-use)
        assert!(
            store
                .consume_pairing_code(b"pairhash", now)
                .unwrap()
                .is_none()
        );

        let inv = store
            .create_invite(CreateInviteInput {
                token_hash: b"invhash".to_vec(),
                server_role: ServerRole::User,
                project_id: Some(proj.id.clone()),
                project_role: Some(ProjectRole::Member),
                suggested_handle: Some("john".into()),
                email_hint: None,
                created_by: maya.id.clone(),
                expires_at_ms: now + 3_600_000,
            })
            .unwrap();
        store.consume_invite(&inv.id, &maya.id, now).unwrap();
        assert!(store.consume_invite(&inv.id, &maya.id, now).is_err());

        store
            .create_device_code(CreateDeviceCodeInput {
                device_code_hash: b"devhash".to_vec(),
                user_code: "ABCD-EFGH".into(),
                client_name: "estado-cli".into(),
                scopes: vec!["project:read".into()],
                grant_kind: "user_device".into(),
                action_hint: None,
                policy_json: None,
                interval_secs: 5,
                expires_at_ms: now + 600_000,
            })
            .unwrap();
        assert_eq!(
            store.poll_device_code(b"devhash", now).unwrap().unwrap().1,
            DeviceCodeStatus::Pending
        );
        store
            .decide_device_code("ABCD-EFGH", &maya.id, true, now)
            .unwrap()
            .unwrap();
        assert!(
            store
                .consume_approved_device_code(b"devhash", now)
                .unwrap()
                .is_some()
        );
        assert!(
            store
                .consume_approved_device_code(b"devhash", now)
                .unwrap()
                .is_none()
        );

        // Revoking credential immediately invalidates auth
        store.revoke_credential(&cred.id, &maya.id, now).unwrap();
        assert!(
            store
                .authenticate_token(&[1, 2, 3, 4], now)
                .unwrap()
                .is_none()
        );

        // 3. BYOA party & single active coordinator transfer
        let owl = store
            .ensure_principal(EnsurePrincipalInput {
                kind: PrincipalKind::Agent,
                handle: "maya/agy-owl".into(),
                display_name: "Owl".into(),
                owner_principal_id: Some(maya.id.clone()),
                color: None,
            })
            .unwrap();
        let fox = store
            .ensure_principal(EnsurePrincipalInput {
                kind: PrincipalKind::Agent,
                handle: "maya/codex-fox".into(),
                display_name: "Fox".into(),
                owner_principal_id: Some(maya.id.clone()),
                color: None,
            })
            .unwrap();
        for a in [&owl, &fox] {
            store
                .upsert_project_agent(
                    &actor,
                    UpsertProjectAgentInput {
                        project_id: proj.id.clone(),
                        principal_id: a.id.clone(),
                        owner_principal_id: Some(maya.id.clone()),
                        tool: Some("agy".into()),
                        role_profile: AgentRoleProfile::Worker,
                        pool_mode: PoolMode::OwnerPool,
                        max_concurrent_tasks: 2,
                        min_quota_pct: Some(15),
                        capabilities: vec!["rust".into()],
                        delivery_mode: DeliveryMode::Push,
                        session_id: None,
                        worktree_path: None,
                    },
                )
                .unwrap();
        }

        let t1 = store
            .set_project_coordinator(&actor, &proj.id, &owl.id, None)
            .unwrap();
        assert_eq!(t1.previous_coordinator, None);
        assert!(t1.new_coordinator.is_coordinator);

        let t2 = store
            .set_project_coordinator(&actor, &proj.id, &fox.id, Some("quota low".into()))
            .unwrap();
        assert_eq!(t2.previous_coordinator, Some(owl.id.clone()));
        assert_eq!(
            store
                .get_project_coordinator(&proj.id)
                .unwrap()
                .unwrap()
                .principal_id,
            fox.id
        );

        // 4. Ephemeral telemetry MUST write zero rows to `events`
        let seq_before = store.latest_seq(&proj.id).unwrap();
        let tel = store
            .upsert_telemetry(UpsertTelemetryInput {
                principal_id: owl.id.clone(),
                project_id: proj.id.clone(),
                presence_state: PresenceState::Listening,
                delivery_mode: DeliveryMode::Push,
                short_term_pct: Some(72),
                short_term_resets_at_ms: Some(now + 3_600_000),
                long_term_pct: Some(85),
                long_term_resets_at_ms: None,
                quota_state: QuotaState::Ok,
                current_task_id: None,
                approval_summary: None,
                approval_since_ms: None,
                approval_source: None,
            })
            .unwrap();
        assert_eq!(tel.short_term_pct, Some(72));
        assert_eq!(
            store.latest_seq(&proj.id).unwrap(),
            seq_before,
            "telemetry updates must never append to the permanent events table"
        );

        // 5. Deduplicated 3-tier calm inbox
        let first = store
            .enqueue_inbox_item(EnqueueInboxInput {
                project_id: proj.id.clone(),
                recipient_principal_id: maya.id.clone(),
                tier: InboxTier::Blocking,
                kind: "question.asked".into(),
                entity_kind: None,
                entity_id: None,
                thread_id: None,
                message_id: None,
                payload: serde_json::json!({"q": "Q1"}),
                dedupe_key: Some("q:Q1".into()),
            })
            .unwrap();
        assert!(first.is_some());
        let dup = store
            .enqueue_inbox_item(EnqueueInboxInput {
                project_id: proj.id.clone(),
                recipient_principal_id: maya.id.clone(),
                tier: InboxTier::Blocking,
                kind: "question.asked".into(),
                entity_kind: None,
                entity_id: None,
                thread_id: None,
                message_id: None,
                payload: serde_json::json!({"q": "Q1"}),
                dedupe_key: Some("q:Q1".into()),
            })
            .unwrap();
        assert!(
            dup.is_none(),
            "active dedupe_key must suppress duplicate inbox item"
        );

        let items = store
            .list_inbox_items(&maya.id, Some(&proj.id), None, false, 50)
            .unwrap();
        assert_eq!(items.len(), 1);
        assert!(store.ack_inbox_item(&maya.id, &items[0].id, now).unwrap());
        assert!(
            store
                .list_inbox_items(&maya.id, Some(&proj.id), None, false, 50)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn migration_0004_preserves_existing_rows_and_supports_spawner_cascade_revoke() {
        use estado_core::clock;
        use estado_core::identity::{CredentialKind, SpawnerPolicy};
        use estado_core::storage::{
            CreateCredentialInput, CreateDeviceCodeInput, IdentityStore, UpdateProjectPatch,
        };

        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("legacy_v3.db");
        let now = clock::now_ms();

        // Simulate an existing v3 SQLite DB (migrations 1..=3 applied) with existing rows
        // including a pairing_code referencing a credential (FK test!).
        {
            let conn = rusqlite::Connection::open(&db).unwrap();
            conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
            conn.execute_batch(
                "CREATE TABLE schema_migrations (
                     version INTEGER PRIMARY KEY,
                     name TEXT NOT NULL,
                     applied_at_ms INTEGER NOT NULL
                 );",
            )
            .unwrap();
            conn.execute_batch(include_str!("../migrations/0001_init.sql"))
                .unwrap();
            conn.execute_batch(include_str!("../migrations/0002_phase2_identity_party.sql"))
                .unwrap();
            conn.execute_batch(include_str!("../migrations/0003_awaiting_approval.sql"))
                .unwrap();
            for (v, name) in [
                (1i64, "0001_init"),
                (2, "0002_phase2_identity_party"),
                (3, "0003_awaiting_approval"),
            ] {
                conn.execute(
                    "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
                    rusqlite::params![v, name, now],
                )
                .unwrap();
            }
            conn.execute(
                "INSERT INTO principals (id, kind, handle, display_name, active, created_at_ms, updated_at_ms)
                 VALUES ('pri_human', 'human', 'maya', 'Maya', 1, ?1, ?1)",
                [now],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO credentials (
                    id, principal_id, kind, token_prefix, token_hash, name, scopes_json,
                    sliding_ttl_secs, idle_expires_at_ms, absolute_expires_at_ms, created_at_ms
                 ) VALUES ('crd_existing', 'pri_human', 'user_device', 'est_u_old', X'AA11', 'old-laptop', '[\"project:read\"]', 3600, ?1, ?1, ?2)",
                rusqlite::params![now + 3_600_000, now],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO pairing_codes (
                    code_hash, principal_id, created_by_cred_id, device_name, expires_at_ms, created_at_ms
                 ) VALUES (X'BB22', 'pri_human', 'crd_existing', 'Phone', ?1, ?2)",
                rusqlite::params![now + 300_000, now],
            )
            .unwrap();
        }

        // Opening SqliteStorage applies migration 0004 cleanly without losing existing rows.
        let store = SqliteStorage::open(&db).unwrap();
        let existing = store.get_credential("crd_existing").unwrap().unwrap();
        assert_eq!(existing.name, "old-laptop");
        assert_eq!(existing.parent_credential_id, None);
        assert_eq!(existing.policy_json, None);

        let human = store
            .get_principal(&estado_core::ids::PrincipalId("pri_human".into()))
            .unwrap();
        let actor = ActorContext::human(human.id.clone());

        // Project.git_remote create & patch
        let proj = store
            .create_project(
                &actor,
                CreateProjectInput {
                    slug: "repo-proj".into(),
                    name: "Repo Proj".into(),
                    description: String::new(),
                    root_path: None,
                    git_remote: Some("git@github.com:acme/estado.git".into()),
                    code_mode: CodeMode::LocalGit,
                    inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
                },
            )
            .unwrap();
        assert_eq!(
            proj.git_remote.as_deref(),
            Some("git@github.com:acme/estado.git")
        );
        let updated = store
            .update_project(
                &actor,
                &proj.id,
                UpdateProjectPatch {
                    git_remote: Some("https://github.com/acme/estado.git".into()),
                    ..Default::default()
                },
                proj.version,
            )
            .unwrap();
        assert_eq!(
            updated.git_remote.as_deref(),
            Some("https://github.com/acme/estado.git")
        );

        // Device code with grant_kind, action_hint, policy_json
        let policy_val = serde_json::to_value(SpawnerPolicy::default()).unwrap();
        store
            .create_device_code(CreateDeviceCodeInput {
                device_code_hash: b"spawner_dev_hash".to_vec(),
                user_code: "SPWN-1234".into(),
                client_name: "macbook".into(),
                scopes: vec!["agent:enroll".into(), "project:read".into()],
                grant_kind: "agent_spawner".into(),
                action_hint: Some("enroll local coding agents".into()),
                policy_json: Some(policy_val.clone()),
                interval_secs: 5,
                expires_at_ms: now + 600_000,
            })
            .unwrap();
        let dc = store
            .get_device_code_by_user_code("SPWN-1234")
            .unwrap()
            .unwrap();
        assert_eq!(dc.grant_kind, "agent_spawner");
        assert_eq!(
            dc.action_hint.as_deref(),
            Some("enroll local coding agents")
        );
        assert_eq!(dc.policy_json, Some(policy_val.clone()));

        // AgentSpawner parent + 2 child AgentSession credentials + cascade revoke
        let spawner = store
            .create_credential(CreateCredentialInput {
                principal_id: human.id.clone(),
                owner_principal_id: None,
                kind: CredentialKind::AgentSpawner,
                token_prefix: "est_e_spwn".into(),
                token_hash: b"spawner_tok_hash".to_vec(),
                name: "macbook-spawner".into(),
                scopes: vec!["agent:enroll".into(), "project:read".into()],
                project_id: None,
                session_id: None,
                parent_session_id: None,
                parent_credential_id: None,
                policy_json: Some(policy_val),
                sliding_ttl_secs: 90 * 86_400,
                idle_expires_at_ms: now + 90 * 86_400_000,
                absolute_expires_at_ms: now + 90 * 86_400_000,
            })
            .unwrap();
        assert_eq!(spawner.kind, CredentialKind::AgentSpawner);

        let agent = store
            .ensure_principal(EnsurePrincipalInput {
                kind: PrincipalKind::Agent,
                handle: "maya/claude-owl".into(),
                display_name: "Claude Owl".into(),
                owner_principal_id: Some(human.id.clone()),
                color: None,
            })
            .unwrap();
        let c1 = store
            .create_credential(CreateCredentialInput {
                principal_id: agent.id.clone(),
                owner_principal_id: Some(human.id.clone()),
                kind: CredentialKind::AgentSession,
                token_prefix: "est_a_c1".into(),
                token_hash: b"child1_hash".to_vec(),
                name: "child-1".into(),
                scopes: vec!["project:read".into(), "agent:work".into()],
                project_id: Some(proj.id.clone()),
                session_id: Some("s1".into()),
                parent_session_id: None,
                parent_credential_id: Some(spawner.id.clone()),
                policy_json: None,
                sliding_ttl_secs: 3600,
                idle_expires_at_ms: now + 3_600_000,
                absolute_expires_at_ms: now + 3_600_000,
            })
            .unwrap();
        let c2 = store
            .create_credential(CreateCredentialInput {
                principal_id: agent.id.clone(),
                owner_principal_id: Some(human.id.clone()),
                kind: CredentialKind::AgentSession,
                token_prefix: "est_a_c2".into(),
                token_hash: b"child2_hash".to_vec(),
                name: "child-2".into(),
                scopes: vec!["project:read".into(), "agent:work".into()],
                project_id: Some(proj.id.clone()),
                session_id: Some("s2".into()),
                parent_session_id: None,
                parent_credential_id: Some(spawner.id.clone()),
                policy_json: None,
                sliding_ttl_secs: 3600,
                idle_expires_at_ms: now + 3_600_000,
                absolute_expires_at_ms: now + 3_600_000,
            })
            .unwrap();
        assert_eq!(
            store
                .count_active_child_credentials(&spawner.id, now)
                .unwrap(),
            2
        );

        let revoked_ids = store
            .revoke_child_credentials(&spawner.id, &human.id, now)
            .unwrap();
        assert_eq!(revoked_ids.len(), 2);
        assert!(revoked_ids.contains(&c1.id));
        assert!(revoked_ids.contains(&c2.id));
        assert_eq!(
            store
                .count_active_child_credentials(&spawner.id, now)
                .unwrap(),
            0
        );
        assert!(
            store
                .authenticate_token(b"child1_hash", now)
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .authenticate_token(b"child2_hash", now)
                .unwrap()
                .is_none()
        );
    }
}
