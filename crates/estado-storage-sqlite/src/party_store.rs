//! SQLite implementation of `PartyStore`: BYOA agents, single active coordinator transfer,
//! ephemeral `agent_telemetry` (never touches `events`), entity participants, and patrol state.

use crate::SqliteStorage;
use crate::helpers::{append_event, parse_enum, parse_json_vec, to_json_str};
use crate::pool::map_sql_err;
use estado_core::clock;
use estado_core::domain::{ActorContext, EntityKind};
use estado_core::error::{StorageError, StorageResult};
use estado_core::identity::{
    AgentRoleProfile, AgentTelemetry, EntityParticipant, ParticipantRole, PoolMode, ProjectAgent,
};
use estado_core::ids::{PrincipalId, ProjectId, TaskId};
use estado_core::storage::{
    CoordinatorTransferResult, PartyStore, UpsertProjectAgentInput, UpsertTelemetryInput,
};
use rusqlite::{OptionalExtension, Row, params};
use serde_json::json;

const SELECT_AGENT_JOIN: &str = "SELECT
    pa.project_id, pa.principal_id, p.handle, p.display_name,
    pa.owner_principal_id, pa.tool, pa.role_profile, pa.is_coordinator,
    pa.pool_mode, pa.max_concurrent_tasks, pa.min_quota_pct,
    pa.capabilities_json, pa.delivery_mode, pa.session_id,
    pa.worktree_path, pa.active, pa.joined_at_ms, pa.left_at_ms
 FROM project_agents pa
 JOIN principals p ON p.id = pa.principal_id";

fn row_to_project_agent(r: &Row<'_>) -> rusqlite::Result<ProjectAgent> {
    let role_s: String = r.get("role_profile")?;
    let is_coord: i64 = r.get("is_coordinator")?;
    let pool_s: String = r.get("pool_mode")?;
    let max_conc: i64 = r.get("max_concurrent_tasks")?;
    let min_q: Option<i64> = r.get("min_quota_pct")?;
    let caps_s: String = r.get("capabilities_json")?;
    let deliv_s: String = r.get("delivery_mode")?;
    let active: i64 = r.get("active")?;
    Ok(ProjectAgent {
        project_id: ProjectId(r.get("project_id")?),
        principal_id: PrincipalId(r.get("principal_id")?),
        handle: r.get("handle")?,
        display_name: r.get("display_name")?,
        owner_principal_id: r
            .get::<_, Option<String>>("owner_principal_id")?
            .map(PrincipalId),
        tool: r.get("tool")?,
        role_profile: parse_enum(&role_s)?,
        is_coordinator: is_coord != 0,
        pool_mode: parse_enum(&pool_s)?,
        max_concurrent_tasks: max_conc.max(1) as u32,
        min_quota_pct: min_q.map(|v| v as u8),
        capabilities: parse_json_vec(&caps_s)?,
        delivery_mode: parse_enum(&deliv_s)?,
        session_id: r.get("session_id")?,
        worktree_path: r.get("worktree_path")?,
        active: active != 0,
        joined_at_ms: r.get("joined_at_ms")?,
        left_at_ms: r.get("left_at_ms")?,
    })
}

fn row_to_telemetry(r: &Row<'_>) -> rusqlite::Result<AgentTelemetry> {
    let pres_s: String = r.get("presence_state")?;
    let deliv_s: String = r.get("delivery_mode")?;
    let qs_s: String = r.get("quota_state")?;
    let st_pct: Option<i64> = r.get("short_term_pct")?;
    let lt_pct: Option<i64> = r.get("long_term_pct")?;
    Ok(AgentTelemetry {
        principal_id: PrincipalId(r.get("principal_id")?),
        project_id: ProjectId(r.get("project_id")?),
        presence_state: parse_enum(&pres_s)?,
        delivery_mode: parse_enum(&deliv_s)?,
        short_term_pct: st_pct.map(|v| v as u8),
        short_term_resets_at_ms: r.get("short_term_resets_at_ms")?,
        long_term_pct: lt_pct.map(|v| v as u8),
        long_term_resets_at_ms: r.get("long_term_resets_at_ms")?,
        quota_state: parse_enum(&qs_s)?,
        current_task_id: r.get::<_, Option<String>>("current_task_id")?.map(TaskId),
        approval_summary: r.get("approval_summary")?,
        approval_since_ms: r.get("approval_since_ms")?,
        approval_source: r.get("approval_source")?,
        last_heartbeat_at_ms: r.get("last_heartbeat_at_ms")?,
        updated_at_ms: r.get("updated_at_ms")?,
    })
}

fn row_to_participant(r: &Row<'_>) -> rusqlite::Result<EntityParticipant> {
    let ek: String = r.get("entity_kind")?;
    let role_s: String = r.get("role")?;
    Ok(EntityParticipant {
        project_id: ProjectId(r.get("project_id")?),
        entity_kind: parse_enum(&ek)?,
        entity_id: r.get("entity_id")?,
        principal_id: PrincipalId(r.get("principal_id")?),
        role: parse_enum(&role_s)?,
        added_by: r.get::<_, Option<String>>("added_by")?.map(PrincipalId),
        created_at_ms: r.get("created_at_ms")?,
    })
}

impl PartyStore for SqliteStorage {
    fn upsert_project_agent(
        &self,
        actor: &ActorContext,
        input: UpsertProjectAgentInput,
    ) -> StorageResult<ProjectAgent> {
        if input.max_concurrent_tasks == 0 {
            return Err(StorageError::Validation(
                "max_concurrent_tasks must be >= 1".into(),
            ));
        }
        if let Some(q) = input.min_quota_pct
            && q > 100
        {
            return Err(StorageError::Validation(
                "min_quota_pct must be 0..=100".into(),
            ));
        }
        let now_ms = clock::now_ms();
        let caps_json = to_json_str(&input.capabilities)?;
        let (agent, seq) = self.inner.pool.write_tx(|tx| {
            if let Some(tool) = input.tool.as_deref() {
                tx.execute(
                    "UPDATE principals SET tool = COALESCE(tool, ?2), updated_at_ms = ?3 WHERE id = ?1",
                    params![input.principal_id.0, tool, now_ms],
                )
                .map_err(map_sql_err)?;
            }
            tx.execute(
                "INSERT INTO project_agents (
                    project_id, principal_id, owner_principal_id, tool, role_profile,
                    is_coordinator, pool_mode, max_concurrent_tasks, min_quota_pct,
                    capabilities_json, delivery_mode, session_id, worktree_path,
                    active, joined_at_ms, left_at_ms
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5,
                    0, ?6, ?7, ?8,
                    ?9, ?10, ?11, ?12,
                    1, ?13, NULL
                 )
                 ON CONFLICT(project_id, principal_id) DO UPDATE SET
                    owner_principal_id = COALESCE(excluded.owner_principal_id, project_agents.owner_principal_id),
                    tool = COALESCE(excluded.tool, project_agents.tool),
                    role_profile = excluded.role_profile,
                    pool_mode = excluded.pool_mode,
                    max_concurrent_tasks = excluded.max_concurrent_tasks,
                    min_quota_pct = excluded.min_quota_pct,
                    capabilities_json = excluded.capabilities_json,
                    delivery_mode = excluded.delivery_mode,
                    session_id = COALESCE(excluded.session_id, project_agents.session_id),
                    worktree_path = COALESCE(excluded.worktree_path, project_agents.worktree_path),
                    active = 1,
                    left_at_ms = NULL",
                params![
                    input.project_id.0,
                    input.principal_id.0,
                    input.owner_principal_id.as_ref().map(|p| p.0.as_str()),
                    input.tool,
                    input.role_profile.as_str(),
                    input.pool_mode.as_str(),
                    i64::from(input.max_concurrent_tasks),
                    input.min_quota_pct.map(i64::from),
                    caps_json,
                    input.delivery_mode.as_str(),
                    input.session_id,
                    input.worktree_path,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &input.project_id,
                actor,
                "agent.joined",
                None,
                Some(&input.principal_id.0),
                &json!({
                    "principal_id": input.principal_id.0,
                    "role_profile": input.role_profile.as_str(),
                    "pool_mode": input.pool_mode.as_str(),
                    "delivery_mode": input.delivery_mode.as_str(),
                }),
                now_ms,
            )?;
            let agent = tx
                .query_row(
                    &format!("{SELECT_AGENT_JOIN} WHERE pa.project_id = ?1 AND pa.principal_id = ?2"),
                    params![input.project_id.0, input.principal_id.0],
                    row_to_project_agent,
                )
                .map_err(map_sql_err)?;
            Ok((agent, seq))
        })?;
        self.inner.hub.notify(&input.project_id, seq);
        Ok(agent)
    }

    fn get_project_agent(
        &self,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
    ) -> StorageResult<Option<ProjectAgent>> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                &format!("{SELECT_AGENT_JOIN} WHERE pa.project_id = ?1 AND pa.principal_id = ?2"),
                params![project_id.0, principal_id.0],
                row_to_project_agent,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn find_project_agent_by_session(
        &self,
        project_id: &ProjectId,
        owner_principal_id: &PrincipalId,
        session_id: &str,
    ) -> StorageResult<Option<ProjectAgent>> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                &format!(
                    "{SELECT_AGENT_JOIN}
                     WHERE pa.project_id = ?1
                       AND pa.owner_principal_id = ?2
                       AND pa.session_id = ?3
                       AND pa.active = 1"
                ),
                params![project_id.0, owner_principal_id.0, session_id],
                row_to_project_agent,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn list_project_agents(
        &self,
        project_id: &ProjectId,
        active_only: bool,
    ) -> StorageResult<Vec<ProjectAgent>> {
        self.inner.pool.read(|conn| {
            let sql = if active_only {
                format!(
                    "{SELECT_AGENT_JOIN} WHERE pa.project_id = ?1 AND pa.active = 1 ORDER BY pa.is_coordinator DESC, pa.joined_at_ms ASC"
                )
            } else {
                format!(
                    "{SELECT_AGENT_JOIN} WHERE pa.project_id = ?1 ORDER BY pa.active DESC, pa.is_coordinator DESC, pa.joined_at_ms ASC"
                )
            };
            let mut st = conn.prepare(&sql).map_err(map_sql_err)?;
            let out = st
                .query_map([&project_id.0], row_to_project_agent)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn list_all_active_agent_handles(&self) -> StorageResult<Vec<String>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT DISTINCT p.handle
                     FROM project_agents pa
                     JOIN principals p ON p.id = pa.principal_id
                     WHERE pa.active = 1",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map([], |r| r.get::<_, String>(0))
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn set_project_agent_pool(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
        pool_mode: PoolMode,
        max_concurrent_tasks: Option<u32>,
        min_quota_pct: Option<Option<u8>>,
    ) -> StorageResult<ProjectAgent> {
        if let Some(mc) = max_concurrent_tasks
            && mc == 0
        {
            return Err(StorageError::Validation(
                "max_concurrent_tasks must be >= 1".into(),
            ));
        }
        if let Some(Some(q)) = min_quota_pct
            && q > 100
        {
            return Err(StorageError::Validation(
                "min_quota_pct must be 0..=100".into(),
            ));
        }
        let now_ms = clock::now_ms();
        let (agent, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row(
                    &format!(
                        "{SELECT_AGENT_JOIN} WHERE pa.project_id = ?1 AND pa.principal_id = ?2"
                    ),
                    params![project_id.0, principal_id.0],
                    row_to_project_agent,
                )
                .optional()
                .map_err(map_sql_err)?
                .ok_or_else(|| StorageError::NotFound("project agent not found".into()))?;
            let new_max = max_concurrent_tasks.unwrap_or(cur.max_concurrent_tasks);
            let new_min_q = match min_quota_pct {
                Some(v) => v,
                None => cur.min_quota_pct,
            };
            tx.execute(
                "UPDATE project_agents
                 SET pool_mode = ?3, max_concurrent_tasks = ?4, min_quota_pct = ?5
                 WHERE project_id = ?1 AND principal_id = ?2",
                params![
                    project_id.0,
                    principal_id.0,
                    pool_mode.as_str(),
                    i64::from(new_max),
                    new_min_q.map(i64::from),
                ],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                project_id,
                actor,
                "agent.pool_updated",
                None,
                Some(&principal_id.0),
                &json!({
                    "principal_id": principal_id.0,
                    "pool_mode": pool_mode.as_str(),
                    "max_concurrent_tasks": new_max,
                    "min_quota_pct": new_min_q,
                }),
                now_ms,
            )?;
            let updated = tx
                .query_row(
                    &format!(
                        "{SELECT_AGENT_JOIN} WHERE pa.project_id = ?1 AND pa.principal_id = ?2"
                    ),
                    params![project_id.0, principal_id.0],
                    row_to_project_agent,
                )
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(project_id, seq);
        Ok(agent)
    }

    fn set_project_agent_role(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
        role_profile: AgentRoleProfile,
    ) -> StorageResult<ProjectAgent> {
        let now_ms = clock::now_ms();
        let (agent, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row(
                    &format!("{SELECT_AGENT_JOIN} WHERE pa.project_id = ?1 AND pa.principal_id = ?2 AND pa.active = 1"),
                    params![project_id.0, principal_id.0],
                    row_to_project_agent,
                )
                .optional()
                .map_err(map_sql_err)?
                .ok_or_else(|| StorageError::NotFound("active project agent not found".into()))?;

            if role_profile == AgentRoleProfile::Coordinator {
                // Demote any prior coordinator first to preserve the partial unique index.
                tx.execute(
                    "UPDATE project_agents
                     SET is_coordinator = 0,
                         role_profile = CASE WHEN role_profile = 'coordinator' THEN 'worker' ELSE role_profile END
                     WHERE project_id = ?1 AND is_coordinator = 1 AND principal_id != ?2",
                    params![project_id.0, principal_id.0],
                )
                .map_err(map_sql_err)?;
                tx.execute(
                    "UPDATE project_agents
                     SET role_profile = 'coordinator', is_coordinator = 1
                     WHERE project_id = ?1 AND principal_id = ?2",
                    params![project_id.0, principal_id.0],
                )
                .map_err(map_sql_err)?;
            } else {
                tx.execute(
                    "UPDATE project_agents
                     SET role_profile = ?3,
                         is_coordinator = CASE WHEN ?4 = 1 THEN 0 ELSE is_coordinator END
                     WHERE project_id = ?1 AND principal_id = ?2",
                    params![
                        project_id.0,
                        principal_id.0,
                        role_profile.as_str(),
                        i64::from(cur.is_coordinator),
                    ],
                )
                .map_err(map_sql_err)?;
            }

            let seq = append_event(
                tx,
                project_id,
                actor,
                "agent.role_updated",
                None,
                Some(&principal_id.0),
                &json!({
                    "principal_id": principal_id.0,
                    "previous_role": cur.role_profile.as_str(),
                    "role_profile": role_profile.as_str(),
                }),
                now_ms,
            )?;

            let updated = tx
                .query_row(
                    &format!("{SELECT_AGENT_JOIN} WHERE pa.project_id = ?1 AND pa.principal_id = ?2"),
                    params![project_id.0, principal_id.0],
                    row_to_project_agent,
                )
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(project_id, seq);
        Ok(agent)
    }

    fn leave_project_agent(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
    ) -> StorageResult<()> {
        let now_ms = clock::now_ms();
        let seq = self.inner.pool.write_tx(|tx| {
            let changed = tx
                .execute(
                    "UPDATE project_agents
                     SET active = 0, is_coordinator = 0, left_at_ms = ?3
                     WHERE project_id = ?1 AND principal_id = ?2 AND active = 1",
                    params![project_id.0, principal_id.0, now_ms],
                )
                .map_err(map_sql_err)?;
            if changed == 0 {
                return Err(StorageError::NotFound(
                    "active project agent not found".into(),
                ));
            }
            tx.execute(
                "DELETE FROM task_leases WHERE project_id = ?1 AND holder_principal_id = ?2",
                params![project_id.0, principal_id.0],
            )
            .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE tasks
                 SET assignee_principal_id = NULL, version = version + 1, updated_at_ms = ?3
                 WHERE project_id = ?1 AND assignee_principal_id = ?2 AND status != 'done'",
                params![project_id.0, principal_id.0, now_ms],
            )
            .map_err(map_sql_err)?;
            append_event(
                tx,
                project_id,
                actor,
                "agent.left",
                None,
                Some(&principal_id.0),
                &json!({ "principal_id": principal_id.0 }),
                now_ms,
            )
        })?;
        self.inner.hub.notify(project_id, seq);
        Ok(())
    }

    fn set_project_coordinator(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        new_coordinator_id: &PrincipalId,
        handoff_note: Option<String>,
    ) -> StorageResult<CoordinatorTransferResult> {
        let now_ms = clock::now_ms();
        let (res, seq) = self.inner.pool.write_tx(|tx| {
            let target = tx
                .query_row(
                    &format!(
                        "{SELECT_AGENT_JOIN} WHERE pa.project_id = ?1 AND pa.principal_id = ?2 AND pa.active = 1"
                    ),
                    params![project_id.0, new_coordinator_id.0],
                    row_to_project_agent,
                )
                .optional()
                .map_err(map_sql_err)?;
            if target.is_none() {
                return Err(StorageError::NotFound(format!(
                    "active project agent {} not found in project {}",
                    new_coordinator_id.0, project_id.0
                )));
            }

            let prev: Option<String> = tx
                .query_row(
                    "SELECT principal_id FROM project_agents
                     WHERE project_id = ?1 AND is_coordinator = 1 AND active = 1",
                    [&project_id.0],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;

            // Clear prior coordinator first so the partial unique index stays satisfied.
            if prev.as_deref() != Some(new_coordinator_id.0.as_str()) {
                tx.execute(
                    "UPDATE project_agents SET is_coordinator = 0 WHERE project_id = ?1 AND is_coordinator = 1",
                    [&project_id.0],
                )
                .map_err(map_sql_err)?;
                tx.execute(
                    "UPDATE project_agents SET is_coordinator = 1 WHERE project_id = ?1 AND principal_id = ?2",
                    params![project_id.0, new_coordinator_id.0],
                )
                .map_err(map_sql_err)?;
            }

            let seq = append_event(
                tx,
                project_id,
                actor,
                "coordinator.transferred",
                None,
                Some(&new_coordinator_id.0),
                &json!({
                    "previous_coordinator": prev,
                    "new_coordinator": new_coordinator_id.0,
                    "handoff_note": handoff_note,
                }),
                now_ms,
            )?;

            let new_coord = tx
                .query_row(
                    &format!("{SELECT_AGENT_JOIN} WHERE pa.project_id = ?1 AND pa.principal_id = ?2"),
                    params![project_id.0, new_coordinator_id.0],
                    row_to_project_agent,
                )
                .map_err(map_sql_err)?;

            Ok((
                CoordinatorTransferResult {
                    previous_coordinator: prev.map(PrincipalId),
                    new_coordinator: new_coord,
                },
                seq,
            ))
        })?;
        self.inner.hub.notify(project_id, seq);
        Ok(res)
    }

    fn get_project_coordinator(
        &self,
        project_id: &ProjectId,
    ) -> StorageResult<Option<ProjectAgent>> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                &format!(
                    "{SELECT_AGENT_JOIN}
                     WHERE pa.project_id = ?1 AND pa.is_coordinator = 1 AND pa.active = 1"
                ),
                [&project_id.0],
                row_to_project_agent,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn upsert_telemetry(&self, input: UpsertTelemetryInput) -> StorageResult<AgentTelemetry> {
        if let Some(p) = input.short_term_pct
            && p > 100
        {
            return Err(StorageError::Validation(
                "short_term_pct must be 0..=100".into(),
            ));
        }
        if let Some(p) = input.long_term_pct
            && p > 100
        {
            return Err(StorageError::Validation(
                "long_term_pct must be 0..=100".into(),
            ));
        }
        let now_ms = clock::now_ms();
        let approval_summary =
            if input.presence_state == estado_core::identity::PresenceState::AwaitingApproval {
                input.approval_summary
            } else {
                None
            };
        let approval_since_ms =
            if input.presence_state == estado_core::identity::PresenceState::AwaitingApproval {
                Some(input.approval_since_ms.unwrap_or(now_ms))
            } else {
                None
            };
        let approval_source =
            if input.presence_state == estado_core::identity::PresenceState::AwaitingApproval {
                input.approval_source
            } else {
                None
            };
        // Strictly ephemeral: writes ONLY to `agent_telemetry`, NEVER to `events`.
        self.inner.pool.write_tx(|tx| {
            tx.execute(
                "INSERT INTO agent_telemetry (
                    principal_id, project_id, presence_state, delivery_mode,
                    short_term_pct, short_term_resets_at_ms,
                    long_term_pct, long_term_resets_at_ms,
                    quota_state, current_task_id,
                    approval_summary, approval_since_ms, approval_source,
                    last_heartbeat_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14)
                 ON CONFLICT(project_id, principal_id) DO UPDATE SET
                    presence_state = excluded.presence_state,
                    delivery_mode = excluded.delivery_mode,
                    short_term_pct = excluded.short_term_pct,
                    short_term_resets_at_ms = excluded.short_term_resets_at_ms,
                    long_term_pct = excluded.long_term_pct,
                    long_term_resets_at_ms = excluded.long_term_resets_at_ms,
                    quota_state = excluded.quota_state,
                    current_task_id = excluded.current_task_id,
                    approval_summary = excluded.approval_summary,
                    approval_since_ms = excluded.approval_since_ms,
                    approval_source = excluded.approval_source,
                    last_heartbeat_at_ms = excluded.last_heartbeat_at_ms,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    input.principal_id.0,
                    input.project_id.0,
                    input.presence_state.as_str(),
                    input.delivery_mode.as_str(),
                    input.short_term_pct.map(i64::from),
                    input.short_term_resets_at_ms,
                    input.long_term_pct.map(i64::from),
                    input.long_term_resets_at_ms,
                    input.quota_state.as_str(),
                    input.current_task_id.as_ref().map(|t| t.0.as_str()),
                    approval_summary,
                    approval_since_ms,
                    approval_source,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            tx.query_row(
                "SELECT * FROM agent_telemetry WHERE project_id = ?1 AND principal_id = ?2",
                params![input.project_id.0, input.principal_id.0],
                row_to_telemetry,
            )
            .map_err(map_sql_err)
        })
    }

    fn list_telemetry(&self, project_id: &ProjectId) -> StorageResult<Vec<AgentTelemetry>> {
        let now_ms = clock::now_ms();
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM agent_telemetry WHERE project_id = ?1 ORDER BY updated_at_ms DESC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map([&project_id.0], row_to_telemetry)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?
                .into_iter()
                .map(|t| t.effective(now_ms))
                .collect();
            Ok(out)
        })
    }

    fn reset_all_presence_offline(&self) -> StorageResult<usize> {
        let now_ms = clock::now_ms();
        self.inner.pool.write_tx(|tx| {
            let updated = tx
                .execute(
                    "UPDATE agent_telemetry
                     SET presence_state = 'offline',
                         approval_summary = NULL,
                         approval_since_ms = NULL,
                         approval_source = NULL,
                         updated_at_ms = ?1
                     WHERE presence_state != 'offline'",
                    params![now_ms],
                )
                .map_err(map_sql_err)?;
            Ok(updated)
        })
    }

    fn add_entity_participant(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        entity_kind: EntityKind,
        entity_id: &str,
        principal_id: &PrincipalId,
        role: ParticipantRole,
    ) -> StorageResult<EntityParticipant> {
        let now_ms = clock::now_ms();
        let (part, seq) = self.inner.pool.write_tx(|tx| {
            tx.execute(
                "INSERT INTO entity_participants (
                    project_id, entity_kind, entity_id, principal_id, role, added_by, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(project_id, entity_kind, entity_id, principal_id, role) DO NOTHING",
                params![
                    project_id.0,
                    entity_kind.as_str(),
                    entity_id,
                    principal_id.0,
                    role.as_str(),
                    actor.actor_principal_id.0,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                project_id,
                actor,
                "participant.added",
                Some(entity_kind.as_str()),
                Some(entity_id),
                &json!({ "principal_id": principal_id.0, "role": role.as_str() }),
                now_ms,
            )?;
            let p = tx
                .query_row(
                    "SELECT * FROM entity_participants
                     WHERE project_id = ?1 AND entity_kind = ?2 AND entity_id = ?3
                       AND principal_id = ?4 AND role = ?5",
                    params![
                        project_id.0,
                        entity_kind.as_str(),
                        entity_id,
                        principal_id.0,
                        role.as_str(),
                    ],
                    row_to_participant,
                )
                .map_err(map_sql_err)?;
            Ok((p, seq))
        })?;
        self.inner.hub.notify(project_id, seq);
        Ok(part)
    }

    fn list_entity_participants(
        &self,
        project_id: &ProjectId,
        entity_kind: EntityKind,
        entity_id: &str,
    ) -> StorageResult<Vec<EntityParticipant>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM entity_participants
                     WHERE project_id = ?1 AND entity_kind = ?2 AND entity_id = ?3
                     ORDER BY created_at_ms ASC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map(
                    params![project_id.0, entity_kind.as_str(), entity_id],
                    row_to_participant,
                )
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn get_project_patrol_state(
        &self,
        project_id: &ProjectId,
    ) -> StorageResult<(i64, Option<i64>)> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT last_patrol_seq, last_patrol_at_ms FROM projects WHERE id = ?1",
                [&project_id.0],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .map_err(map_sql_err)
        })
    }

    fn record_project_patrol(
        &self,
        project_id: &ProjectId,
        patrol_seq: i64,
        now_ms: i64,
    ) -> StorageResult<()> {
        self.inner.pool.write_tx(|tx| {
            let changed = tx
                .execute(
                    "UPDATE projects SET last_patrol_seq = ?2, last_patrol_at_ms = ?3 WHERE id = ?1",
                    params![project_id.0, patrol_seq, now_ms],
                )
                .map_err(map_sql_err)?;
            if changed == 0 {
                return Err(StorageError::NotFound(format!("project {}", project_id.0)));
            }
            Ok(())
        })
    }
}
