//! `ProjectStore` implementation on SQLite WAL.

use crate::SqliteStorage;
use crate::helpers::{append_event, row_to_principal, row_to_project};
use crate::pool::map_sql_err;
use estado_core::clock;
use estado_core::domain::{ActorContext, Principal, Project};
use estado_core::error::{StorageError, StorageResult};
use estado_core::ids::{PrincipalId, ProjectId, RoomId};
use estado_core::storage::{
    CreateProjectInput, EnsurePrincipalInput, ProjectStore, UpdateProjectPatch,
};
use rusqlite::{OptionalExtension, params};
use serde_json::json;

impl ProjectStore for SqliteStorage {
    fn ensure_principal(&self, input: EnsurePrincipalInput) -> StorageResult<Principal> {
        let handle = input
            .handle
            .trim()
            .trim_start_matches('@')
            .to_ascii_lowercase();
        if handle.is_empty() {
            return Err(StorageError::Validation(
                "principal handle cannot be empty".into(),
            ));
        }
        let now_ms = clock::now_ms();
        self.inner.pool.write_tx(|tx| {
            if let Some(existing) = tx
                .query_row(
                    "SELECT * FROM principals WHERE handle = ?1",
                    [&handle],
                    row_to_principal,
                )
                .optional()
                .map_err(map_sql_err)?
            {
                return Ok(existing);
            }
            let id = PrincipalId::new();
            tx.execute(
                "INSERT INTO principals (
                    id, kind, handle, display_name, owner_principal_id, color,
                    active, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?7)",
                params![
                    id.0,
                    input.kind.as_str(),
                    handle,
                    input.display_name,
                    input.owner_principal_id.as_ref().map(|p| p.0.as_str()),
                    input.color.as_deref(),
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            tx.query_row(
                "SELECT * FROM principals WHERE id = ?1",
                [&id.0],
                row_to_principal,
            )
            .map_err(map_sql_err)
        })
    }

    fn get_principal(&self, id: &PrincipalId) -> StorageResult<Principal> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM principals WHERE id = ?1",
                [&id.0],
                row_to_principal,
            )
            .map_err(map_sql_err)
        })
    }

    fn get_principal_by_handle(&self, handle: &str) -> StorageResult<Option<Principal>> {
        let normalized = handle.trim().trim_start_matches('@').to_ascii_lowercase();
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM principals WHERE handle = ?1",
                [&normalized],
                row_to_principal,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn create_project(
        &self,
        actor: &ActorContext,
        input: CreateProjectInput,
    ) -> StorageResult<Project> {
        if input.slug.trim().is_empty() || input.name.trim().is_empty() {
            return Err(StorageError::Validation(
                "project slug and name cannot be empty".into(),
            ));
        }
        let now_ms = clock::now_ms();
        let (project, seq) = self.inner.pool.write_tx(|tx| {
            let pid = ProjectId::new();
            tx.execute(
                "INSERT INTO projects (
                    id, slug, name, description, root_path, git_remote, code_mode,
                    paused, paused_reason, paused_at_ms, patrol_interval_secs,
                    inbound_trust_policy, max_gate_retries,
                    created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, NULL, NULL, 1800, ?8, 3, ?9, ?9)",
                params![
                    pid.0,
                    input.slug,
                    input.name,
                    input.description,
                    input.root_path.as_deref(),
                    input.git_remote.as_deref(),
                    input.code_mode.as_str(),
                    input.inbound_trust_policy.as_str(),
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;

            // Seed default #general room with coordinator_watch = 1
            let room_id = RoomId::new();
            tx.execute(
                "INSERT INTO rooms (
                    id, project_id, slug, name, description, coordinator_watch,
                    archived, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, 'general', 'General', 'Project-wide planning and discussion', 1, 0, ?3, ?3)",
                params![room_id.0, pid.0, now_ms],
            )
            .map_err(map_sql_err)?;

            let seq = append_event(
                tx,
                &pid,
                actor,
                "project.created",
                Some("project"),
                Some(&pid.0),
                &json!({ "slug": input.slug, "name": input.name, "code_mode": input.code_mode.as_str() }),
                now_ms,
            )?;

            let project = tx
                .query_row("SELECT * FROM projects WHERE id = ?1", [&pid.0], row_to_project)
                .map_err(map_sql_err)?;
            Ok((project, seq))
        })?;
        self.inner.hub.notify(&project.id, seq);
        Ok(project)
    }

    fn get_project(&self, id: &ProjectId) -> StorageResult<Project> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM projects WHERE id = ?1",
                [&id.0],
                row_to_project,
            )
            .map_err(map_sql_err)
        })
    }

    fn get_project_by_slug(&self, slug: &str) -> StorageResult<Option<Project>> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM projects WHERE slug = ?1",
                [slug],
                row_to_project,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn list_projects(&self) -> StorageResult<Vec<Project>> {
        self.inner.pool.read(|conn| {
            let mut stmt = conn
                .prepare("SELECT * FROM projects ORDER BY created_at_ms ASC")
                .map_err(map_sql_err)?;
            let rows = stmt
                .query_map([], row_to_project)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(rows)
        })
    }

    fn update_project(
        &self,
        actor: &ActorContext,
        id: &ProjectId,
        patch: UpdateProjectPatch,
        expected_version: i64,
    ) -> StorageResult<Project> {
        let now_ms = clock::now_ms();
        let (project, seq) = self.inner.pool.write_tx(|tx| {
            let current = tx
                .query_row(
                    "SELECT * FROM projects WHERE id = ?1",
                    [&id.0],
                    row_to_project,
                )
                .map_err(map_sql_err)?;
            if current.version != expected_version {
                return Err(StorageError::VersionConflict {
                    expected: expected_version,
                    actual: current.version,
                });
            }
            let name = patch.name.unwrap_or(current.name);
            let description = patch.description.unwrap_or(current.description);
            let git_remote = patch.git_remote.or(current.git_remote);
            let code_mode = patch.code_mode.unwrap_or(current.code_mode);
            let patrol = patch
                .patrol_interval_secs
                .unwrap_or(current.patrol_interval_secs);
            let trust = patch
                .inbound_trust_policy
                .unwrap_or(current.inbound_trust_policy);
            let retries = patch.max_gate_retries.unwrap_or(current.max_gate_retries);

            tx.execute(
                "UPDATE projects SET
                    name = ?2, description = ?3, git_remote = ?4, code_mode = ?5,
                    patrol_interval_secs = ?6, inbound_trust_policy = ?7,
                    max_gate_retries = ?8, version = version + 1, updated_at_ms = ?9
                 WHERE id = ?1 AND version = ?10",
                params![
                    id.0,
                    name,
                    description,
                    git_remote.as_deref(),
                    code_mode.as_str(),
                    patrol,
                    trust.as_str(),
                    retries as i64,
                    now_ms,
                    expected_version,
                ],
            )
            .map_err(map_sql_err)?;

            let seq = append_event(
                tx,
                id,
                actor,
                "project.updated",
                Some("project"),
                Some(&id.0),
                &json!({ "name": name, "code_mode": code_mode.as_str() }),
                now_ms,
            )?;

            let updated = tx
                .query_row(
                    "SELECT * FROM projects WHERE id = ?1",
                    [&id.0],
                    row_to_project,
                )
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&project.id, seq);
        Ok(project)
    }

    fn set_project_paused(
        &self,
        actor: &ActorContext,
        id: &ProjectId,
        paused: bool,
        reason: Option<String>,
    ) -> StorageResult<Project> {
        let now_ms = clock::now_ms();
        let (project, seq) = self.inner.pool.write_tx(|tx| {
            let paused_int: i64 = if paused { 1 } else { 0 };
            let paused_at: Option<i64> = if paused { Some(now_ms) } else { None };
            let paused_reason = if paused { reason.clone() } else { None };
            let rows = tx
                .execute(
                    "UPDATE projects SET paused = ?2, paused_reason = ?3, paused_at_ms = ?4,
                     version = version + 1, updated_at_ms = ?5 WHERE id = ?1",
                    params![
                        id.0,
                        paused_int,
                        paused_reason.as_deref(),
                        paused_at,
                        now_ms
                    ],
                )
                .map_err(map_sql_err)?;
            if rows == 0 {
                return Err(StorageError::NotFound(format!("project {}", id.0)));
            }
            let kind = if paused {
                "project.paused"
            } else {
                "project.resumed"
            };
            let seq = append_event(
                tx,
                id,
                actor,
                kind,
                Some("project"),
                Some(&id.0),
                &json!({ "paused": paused, "reason": reason }),
                now_ms,
            )?;
            let updated = tx
                .query_row(
                    "SELECT * FROM projects WHERE id = ?1",
                    [&id.0],
                    row_to_project,
                )
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&project.id, seq);
        Ok(project)
    }

    fn delete_project(&self, _actor: &ActorContext, id: &ProjectId) -> StorageResult<()> {
        self.inner.pool.write_tx(|tx| {
            // Remove search documents first so `trg_sdocs_ad` cleans the FTS5 virtual table.
            tx.execute(
                "DELETE FROM search_documents WHERE project_id = ?1",
                [&id.0],
            )
            .map_err(map_sql_err)?;
            let rows = tx
                .execute("DELETE FROM projects WHERE id = ?1", [&id.0])
                .map_err(map_sql_err)?;
            if rows == 0 {
                return Err(StorageError::NotFound(format!("project {}", id.0)));
            }
            Ok(())
        })
    }
}
