//! SQLite WAL + FTS5 implementation of `estado_core::storage::Storage`.

pub mod event_hub;
mod helpers;
pub mod pool;
mod project_store;
mod collab_store;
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
        let pool = SqlitePool::open(path, read_pool_size)?;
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
    use estado_core::domain::{ActorContext, CodeMode, InboundTrustPolicy, PrincipalKind, TaskSize};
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
                handle: "mikel".into(),
                display_name: "Mikel".into(),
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
        assert!(err.is_err(), "SQLite CHECK constraint must reject open task with pct=100");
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
                handle: "mikel".into(),
                display_name: "Mikel".into(),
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

        let ev = stream.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        h.join().unwrap();
        assert_eq!(ev.seq, 2);
        assert_eq!(ev.kind, "task.created");
    }
}
