//! `WorkStore` implementation: Milestones, Epics, Tasks/Subtasks, DAG deps, atomic leases, spans & scope_ledger.

use crate::SqliteStorage;
use crate::helpers::{
    append_event, append_scope_ledger, record_status_span, resolve_task_milestone_id, row_to_dep,
    row_to_epic, row_to_lease, row_to_milestone, row_to_scope_ledger, row_to_span, row_to_task,
    to_json_str,
};
use crate::pool::map_sql_err;
use estado_core::clock;
use estado_core::domain::{
    ActorContext, Epic, EpicStatus, Milestone, ScopeLedgerEntry, ScopeLedgerReason, Task,
    TaskDependency, TaskLease, TaskSize, TaskStateSpan, TaskStatus,
};
use estado_core::error::{StorageError, StorageResult};
use estado_core::ids::{EpicId, MilestoneId, PrincipalId, ProjectId, TaskId};
use estado_core::storage::{
    ClaimOutcome, ClaimRequest, CompletedSample, CreateEpicInput, CreateMilestoneInput,
    CreateSubtaskInput, CreateTaskInput, TaskFilter, TaskTransition, UpdateEpicPatch,
    UpdateMilestonePatch, UpdateTaskPatch, WorkStore,
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde_json::json;
use std::collections::{HashSet, VecDeque};

fn check_not_paused(tx: &Transaction<'_>, project_id: &ProjectId) -> StorageResult<()> {
    let (paused, reason): (i64, Option<String>) = tx
        .query_row(
            "SELECT paused, paused_reason FROM projects WHERE id = ?1",
            [&project_id.0],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(map_sql_err)?;
    if paused != 0 {
        return Err(StorageError::ProjectPaused {
            reason: reason.unwrap_or_else(|| "project paused".into()),
        });
    }
    Ok(())
}

/// Returns true if `start` can reach `target` via existing `task_dependencies` edges.
fn has_path(tx: &Transaction<'_>, start: &TaskId, target: &TaskId) -> StorageResult<bool> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    queue.push_back(start.0.clone());
    visited.insert(start.0.clone());

    let mut stmt = tx
        .prepare("SELECT depends_on_task_id FROM task_dependencies WHERE task_id = ?1")
        .map_err(map_sql_err)?;

    while let Some(curr) = queue.pop_front() {
        let nexts = stmt
            .query_map([&curr], |r| r.get::<_, String>(0))
            .map_err(map_sql_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_sql_err)?;
        for n in nexts {
            if n == target.0 {
                return Ok(true);
            }
            if visited.insert(n.clone()) {
                queue.push_back(n);
            }
        }
    }
    Ok(false)
}

impl WorkStore for SqliteStorage {
    fn create_milestone(
        &self,
        actor: &ActorContext,
        input: CreateMilestoneInput,
    ) -> StorageResult<Milestone> {
        let now_ms = clock::now_ms();
        let (ms, seq) = self.inner.pool.write_tx(|tx| {
            let num: i64 = tx
                .query_row(
                    "UPDATE projects SET next_milestone_num = next_milestone_num + 1 WHERE id = ?1 RETURNING next_milestone_num",
                    [&input.project_id.0],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)?;
            let id = MilestoneId::new();
            tx.execute(
                "INSERT INTO milestones (
                    id, project_id, num, slug, title, description, target_date,
                    status, sort_order, version, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'open', ?3, 1, ?8, ?8)",
                params![
                    id.0,
                    input.project_id.0,
                    num,
                    input.slug,
                    input.title,
                    input.description,
                    input.target_date.as_deref(),
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &input.project_id,
                actor,
                "milestone.created",
                Some("milestone"),
                Some(&id.0),
                &json!({ "num": num, "slug": input.slug, "title": input.title }),
                now_ms,
            )?;
            let ms = tx
                .query_row("SELECT * FROM milestones WHERE id = ?1", [&id.0], row_to_milestone)
                .map_err(map_sql_err)?;
            Ok((ms, seq))
        })?;
        self.inner.hub.notify(&ms.project_id, seq);
        Ok(ms)
    }

    fn list_milestones(&self, project_id: &ProjectId) -> StorageResult<Vec<Milestone>> {
        self.inner.pool.read(|conn| {
            let mut stmt = conn
                .prepare("SELECT * FROM milestones WHERE project_id = ?1 ORDER BY sort_order ASC, num ASC")
                .map_err(map_sql_err)?;
            let out = stmt
                .query_map([&project_id.0], row_to_milestone)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn update_milestone(
        &self,
        actor: &ActorContext,
        id: &MilestoneId,
        patch: UpdateMilestonePatch,
        expected_version: i64,
    ) -> StorageResult<Milestone> {
        let now_ms = clock::now_ms();
        let (ms, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row(
                    "SELECT * FROM milestones WHERE id = ?1",
                    [&id.0],
                    row_to_milestone,
                )
                .map_err(map_sql_err)?;
            if cur.version != expected_version {
                return Err(StorageError::VersionConflict {
                    expected: expected_version,
                    actual: cur.version,
                });
            }
            let title = patch.title.unwrap_or(cur.title);
            let description = patch.description.unwrap_or(cur.description);
            let target_date = patch.target_date.unwrap_or(cur.target_date);
            let sort_order = patch.sort_order.unwrap_or(cur.sort_order);
            tx.execute(
                "UPDATE milestones SET title = ?2, description = ?3, target_date = ?4,
                 sort_order = ?5, version = version + 1, updated_at_ms = ?6 WHERE id = ?1",
                params![
                    id.0,
                    title,
                    description,
                    target_date.as_deref(),
                    sort_order,
                    now_ms
                ],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                "milestone.updated",
                Some("milestone"),
                Some(&id.0),
                &json!({ "title": title }),
                now_ms,
            )?;
            let updated = tx
                .query_row(
                    "SELECT * FROM milestones WHERE id = ?1",
                    [&id.0],
                    row_to_milestone,
                )
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&ms.project_id, seq);
        Ok(ms)
    }

    fn complete_milestone(
        &self,
        actor: &ActorContext,
        id: &MilestoneId,
        force: bool,
    ) -> StorageResult<Milestone> {
        let now_ms = clock::now_ms();
        let (ms, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row("SELECT * FROM milestones WHERE id = ?1", [&id.0], row_to_milestone)
                .map_err(map_sql_err)?;
            if !force {
                let mut open_children: Vec<String> = Vec::new();
                {
                    let mut st = tx
                        .prepare("SELECT 'E' || num FROM epics WHERE milestone_id = ?1 AND status NOT IN ('done', 'cancelled')")
                        .map_err(map_sql_err)?;
                    for r in st.query_map([&id.0], |r| r.get::<_, String>(0)).map_err(map_sql_err)? {
                        open_children.push(r.map_err(map_sql_err)?);
                    }
                }
                {
                    let mut st = tx
                        .prepare("SELECT code FROM tasks WHERE milestone_id = ?1 AND deleted_at_ms IS NULL AND status NOT IN ('done', 'cancelled')")
                        .map_err(map_sql_err)?;
                    for r in st.query_map([&id.0], |r| r.get::<_, String>(0)).map_err(map_sql_err)? {
                        open_children.push(r.map_err(map_sql_err)?);
                    }
                }
                if !open_children.is_empty() {
                    return Err(StorageError::UnfinishedChildren(open_children));
                }
            }
            tx.execute(
                "UPDATE milestones SET status = 'done', closed_at_ms = ?2, version = version + 1, updated_at_ms = ?2 WHERE id = ?1",
                params![id.0, now_ms],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                "milestone.done",
                Some("milestone"),
                Some(&id.0),
                &json!({ "force": force }),
                now_ms,
            )?;
            let updated = tx
                .query_row("SELECT * FROM milestones WHERE id = ?1", [&id.0], row_to_milestone)
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&ms.project_id, seq);
        Ok(ms)
    }

    fn create_epic(&self, actor: &ActorContext, input: CreateEpicInput) -> StorageResult<Epic> {
        if input.priority > 3 {
            return Err(StorageError::Validation("priority must be 0..=3".into()));
        }
        let now_ms = clock::now_ms();
        let (epic, seq) = self.inner.pool.write_tx(|tx| {
            let num: i64 = tx
                .query_row(
                    "UPDATE projects SET next_epic_num = next_epic_num + 1 WHERE id = ?1 RETURNING next_epic_num",
                    [&input.project_id.0],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)?;
            let id = EpicId::new();
            tx.execute(
                "INSERT INTO epics (
                    id, project_id, num, milestone_id, title, outcome, description,
                    status, priority, sort_order, version, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'defined', ?8, ?3, 1, ?9, ?9)",
                params![
                    id.0,
                    input.project_id.0,
                    num,
                    input.milestone_id.as_ref().map(|m| m.0.as_str()),
                    input.title,
                    input.outcome,
                    input.description,
                    input.priority as i64,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &input.project_id,
                actor,
                "epic.created",
                Some("epic"),
                Some(&id.0),
                &json!({ "num": num, "title": input.title, "outcome": input.outcome }),
                now_ms,
            )?;
            let epic = tx
                .query_row("SELECT * FROM epics WHERE id = ?1", [&id.0], row_to_epic)
                .map_err(map_sql_err)?;
            Ok((epic, seq))
        })?;
        self.inner.hub.notify(&epic.project_id, seq);
        Ok(epic)
    }

    fn list_epics(&self, project_id: &ProjectId) -> StorageResult<Vec<Epic>> {
        self.inner.pool.read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT * FROM epics WHERE project_id = ?1 ORDER BY sort_order ASC, num ASC",
                )
                .map_err(map_sql_err)?;
            let out = stmt
                .query_map([&project_id.0], row_to_epic)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn update_epic(
        &self,
        actor: &ActorContext,
        id: &EpicId,
        patch: UpdateEpicPatch,
        expected_version: i64,
    ) -> StorageResult<Epic> {
        let now_ms = clock::now_ms();
        let (epic, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row("SELECT * FROM epics WHERE id = ?1", [&id.0], row_to_epic)
                .map_err(map_sql_err)?;
            if cur.version != expected_version {
                return Err(StorageError::VersionConflict {
                    expected: expected_version,
                    actual: cur.version,
                });
            }
            let title = patch.title.unwrap_or(cur.title);
            let outcome = patch.outcome.unwrap_or(cur.outcome);
            let description = patch.description.unwrap_or(cur.description);
            let priority = patch.priority.unwrap_or(cur.priority);
            if priority > 3 {
                return Err(StorageError::Validation("priority must be 0..=3".into()));
            }
            let status = patch.status.unwrap_or(cur.status);
            let sort_order = patch.sort_order.unwrap_or(cur.sort_order);
            let closed_at = if status == EpicStatus::Done {
                Some(now_ms)
            } else {
                None
            };
            tx.execute(
                "UPDATE epics SET title = ?2, outcome = ?3, description = ?4, priority = ?5,
                 status = ?6, sort_order = ?7, closed_at_ms = ?8, version = version + 1, updated_at_ms = ?9
                 WHERE id = ?1",
                params![
                    id.0,
                    title,
                    outcome,
                    description,
                    priority as i64,
                    status.as_str(),
                    sort_order,
                    closed_at,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                "epic.updated",
                Some("epic"),
                Some(&id.0),
                &json!({ "title": title, "status": status.as_str() }),
                now_ms,
            )?;
            let updated = tx
                .query_row("SELECT * FROM epics WHERE id = ?1", [&id.0], row_to_epic)
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&epic.project_id, seq);
        Ok(epic)
    }

    fn move_epic_milestone(
        &self,
        actor: &ActorContext,
        id: &EpicId,
        milestone_id: Option<MilestoneId>,
    ) -> StorageResult<Epic> {
        let now_ms = clock::now_ms();
        let (epic, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row("SELECT * FROM epics WHERE id = ?1", [&id.0], row_to_epic)
                .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE epics SET milestone_id = ?2, version = version + 1, updated_at_ms = ?3 WHERE id = ?1",
                params![id.0, milestone_id.as_ref().map(|m| m.0.as_str()), now_ms],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                "epic.moved_milestone",
                Some("epic"),
                Some(&id.0),
                &json!({ "from": cur.milestone_id.map(|m| m.0), "to": milestone_id.as_ref().map(|m| &m.0) }),
                now_ms,
            )?;
            let updated = tx
                .query_row("SELECT * FROM epics WHERE id = ?1", [&id.0], row_to_epic)
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&epic.project_id, seq);
        Ok(epic)
    }

    fn complete_epic(&self, actor: &ActorContext, id: &EpicId, force: bool) -> StorageResult<Epic> {
        let now_ms = clock::now_ms();
        let (epic, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row("SELECT * FROM epics WHERE id = ?1", [&id.0], row_to_epic)
                .map_err(map_sql_err)?;
            if !force {
                let mut st = tx
                    .prepare("SELECT code FROM tasks WHERE epic_id = ?1 AND parent_task_id IS NULL AND deleted_at_ms IS NULL AND status NOT IN ('done', 'cancelled')")
                    .map_err(map_sql_err)?;
                let open: Vec<String> = st
                    .query_map([&id.0], |r| r.get(0))
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?;
                if !open.is_empty() {
                    return Err(StorageError::UnfinishedChildren(open));
                }
            }
            tx.execute(
                "UPDATE epics SET status = 'done', closed_at_ms = ?2, version = version + 1, updated_at_ms = ?2 WHERE id = ?1",
                params![id.0, now_ms],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                "epic.done",
                Some("epic"),
                Some(&id.0),
                &json!({ "force": force }),
                now_ms,
            )?;
            let updated = tx
                .query_row("SELECT * FROM epics WHERE id = ?1", [&id.0], row_to_epic)
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&epic.project_id, seq);
        Ok(epic)
    }

    fn create_task(&self, actor: &ActorContext, input: CreateTaskInput) -> StorageResult<Task> {
        if input.priority > 3 {
            return Err(StorageError::Validation("priority must be 0..=3".into()));
        }
        let now_ms = clock::now_ms();
        let (task, seq) = self.inner.pool.write_tx(|tx| {
            let num: i64 = tx
                .query_row(
                    "UPDATE projects SET next_task_num = next_task_num + 1 WHERE id = ?1 RETURNING next_task_num",
                    [&input.project_id.0],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)?;
            let id = TaskId::new();
            let code = num.to_string();
            let tags_json = to_json_str(&input.area_tags)?;
            let weight = input.size.weight() as i32;
            tx.execute(
                "INSERT INTO tasks (
                    id, project_id, epic_id, milestone_id, parent_task_id,
                    task_num, sub_num, next_sub_num, code, title, description,
                    status, priority, size, size_weight, area_tags_json, pct,
                    assignee_principal_id, created_by_principal_id,
                    created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, NULL, 0, ?6, ?7, ?8, 'defined', ?9, ?10, ?11, ?12, 0, ?13, ?14, ?15, ?15)",
                params![
                    id.0,
                    input.project_id.0,
                    input.epic_id.as_ref().map(|e| e.0.as_str()),
                    input.milestone_id.as_ref().map(|m| m.0.as_str()),
                    num,
                    code,
                    input.title,
                    input.description,
                    input.priority as i64,
                    input.size.as_str(),
                    weight,
                    tags_json,
                    input.assignee_principal_id.as_ref().map(|p| p.0.as_str()),
                    actor.actor_principal_id.0,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;

            record_status_span(
                tx,
                &input.project_id,
                &id,
                TaskStatus::Defined,
                None,
                None,
                actor,
                now_ms,
            )?;
            let seq = append_event(
                tx,
                &input.project_id,
                actor,
                "task.created",
                Some("task"),
                Some(&id.0),
                &json!({ "code": code, "title": input.title, "size": input.size.as_str(), "priority": input.priority }),
                now_ms,
            )?;
            let ms_id = resolve_task_milestone_id(
                tx,
                input.milestone_id.as_ref(),
                input.epic_id.as_ref(),
            )?;
            append_scope_ledger(
                tx,
                &input.project_id,
                ms_id.as_ref(),
                input.epic_id.as_ref(),
                &id,
                weight,
                0,
                ScopeLedgerReason::Created,
                seq,
                now_ms,
            )?;

            let task = tx
                .query_row("SELECT * FROM tasks WHERE id = ?1", [&id.0], row_to_task)
                .map_err(map_sql_err)?;
            Ok((task, seq))
        })?;
        self.inner.hub.notify(&task.project_id, seq);
        Ok(task)
    }

    fn create_subtask(
        &self,
        actor: &ActorContext,
        input: CreateSubtaskInput,
    ) -> StorageResult<Task> {
        if input.priority > 3 {
            return Err(StorageError::Validation("priority must be 0..=3".into()));
        }
        let now_ms = clock::now_ms();
        let (task, seq) = self.inner.pool.write_tx(|tx| {
            let parent = tx
                .query_row(
                    "SELECT * FROM tasks WHERE id = ?1 AND deleted_at_ms IS NULL",
                    [&input.parent_task_id.0],
                    row_to_task,
                )
                .map_err(map_sql_err)?;
            if parent.parent_task_id.is_some() {
                return Err(StorageError::Validation(
                    "subtasks cannot have nested subtasks (max 2 hierarchy levels)".into(),
                ));
            }
            if parent.project_id != input.project_id {
                return Err(StorageError::Validation(
                    "parent task belongs to a different project".into(),
                ));
            }
            let sub_num: i64 = tx
                .query_row(
                    "UPDATE tasks SET next_sub_num = next_sub_num + 1 WHERE id = ?1 RETURNING next_sub_num",
                    [&parent.id.0],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)?;
            let id = TaskId::new();
            let code = format!("{}.{}", parent.task_num, sub_num);
            let tags_json = to_json_str(&input.area_tags)?;
            let weight = input.size.weight() as i32;
            tx.execute(
                "INSERT INTO tasks (
                    id, project_id, epic_id, milestone_id, parent_task_id,
                    task_num, sub_num, next_sub_num, code, title, description,
                    status, priority, size, size_weight, area_tags_json, pct,
                    assignee_principal_id, created_by_principal_id,
                    created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9, ?10, 'defined', ?11, ?12, ?13, ?14, 0, ?15, ?16, ?17, ?17)",
                params![
                    id.0,
                    input.project_id.0,
                    parent.epic_id.as_ref().map(|e| e.0.as_str()),
                    parent.milestone_id.as_ref().map(|m| m.0.as_str()),
                    parent.id.0,
                    parent.task_num as i64,
                    sub_num,
                    code,
                    input.title,
                    input.description,
                    input.priority as i64,
                    input.size.as_str(),
                    weight,
                    tags_json,
                    input.assignee_principal_id.as_ref().map(|p| p.0.as_str()),
                    actor.actor_principal_id.0,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;

            record_status_span(
                tx,
                &input.project_id,
                &id,
                TaskStatus::Defined,
                None,
                None,
                actor,
                now_ms,
            )?;
            let seq = append_event(
                tx,
                &input.project_id,
                actor,
                "subtask.created",
                Some("task"),
                Some(&id.0),
                &json!({ "code": code, "parent": parent.code, "title": input.title, "size": input.size.as_str() }),
                now_ms,
            )?;

            let task = tx
                .query_row("SELECT * FROM tasks WHERE id = ?1", [&id.0], row_to_task)
                .map_err(map_sql_err)?;
            Ok((task, seq))
        })?;
        self.inner.hub.notify(&task.project_id, seq);
        Ok(task)
    }

    fn get_task(&self, id: &TaskId) -> StorageResult<Task> {
        self.inner.pool.read(|conn| {
            conn.query_row("SELECT * FROM tasks WHERE id = ?1", [&id.0], row_to_task)
                .map_err(map_sql_err)
        })
    }

    fn get_task_by_code(&self, project_id: &ProjectId, code: &str) -> StorageResult<Option<Task>> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM tasks WHERE project_id = ?1 AND code = ?2 AND deleted_at_ms IS NULL",
                params![project_id.0, code],
                row_to_task,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn list_tasks(&self, project_id: &ProjectId, filter: &TaskFilter) -> StorageResult<Vec<Task>> {
        self.inner.pool.read(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT * FROM tasks
                     WHERE project_id = ?1
                       AND (?2 = 1 OR deleted_at_ms IS NULL)
                       AND (?3 IS NULL OR epic_id = ?3)
                       AND (?4 IS NULL OR milestone_id = ?4)
                       AND (?5 IS NULL OR parent_task_id = ?5)
                       AND (?6 IS NULL OR status = ?6)
                     ORDER BY task_num ASC, COALESCE(sub_num, 0) ASC",
                )
                .map_err(map_sql_err)?;
            let inc_del: i64 = if filter.include_deleted { 1 } else { 0 };
            let out = stmt
                .query_map(
                    params![
                        project_id.0,
                        inc_del,
                        filter.epic_id.as_ref().map(|e| e.0.as_str()),
                        filter.milestone_id.as_ref().map(|m| m.0.as_str()),
                        filter.parent_task_id.as_ref().map(|t| t.0.as_str()),
                        filter.status.map(|s| s.as_str()),
                    ],
                    row_to_task,
                )
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn update_task(
        &self,
        actor: &ActorContext,
        id: &TaskId,
        patch: UpdateTaskPatch,
        expected_version: i64,
    ) -> StorageResult<Task> {
        let now_ms = clock::now_ms();
        let (task, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row("SELECT * FROM tasks WHERE id = ?1", [&id.0], row_to_task)
                .map_err(map_sql_err)?;
            if cur.version != expected_version {
                return Err(StorageError::VersionConflict {
                    expected: expected_version,
                    actual: cur.version,
                });
            }
            let title = patch.title.unwrap_or(cur.title);
            let description = patch.description.unwrap_or(cur.description);
            let priority = patch.priority.unwrap_or(cur.priority);
            if priority > 3 {
                return Err(StorageError::Validation("priority must be 0..=3".into()));
            }
            let size = patch.size.unwrap_or(cur.size);
            let epic_id = patch.epic_id.unwrap_or(cur.epic_id.clone());
            let milestone_id = patch.milestone_id.unwrap_or(cur.milestone_id.clone());
            let area_tags = patch.area_tags.unwrap_or(cur.area_tags);
            let assignee = patch
                .assignee_principal_id
                .unwrap_or(cur.assignee_principal_id);
            let branch = patch.branch.unwrap_or(cur.branch);
            let commit_sha = patch.commit_sha.unwrap_or(cur.commit_sha);
            let pr_url = patch.pr_url.unwrap_or(cur.pr_url);
            let no_commit = patch.no_commit.unwrap_or(cur.no_commit);
            let status_msg = match patch.status_msg {
                Some(Some(s)) => {
                    let trimmed = s.trim().to_string();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed)
                    }
                }
                Some(None) => None,
                None => cur.status_msg,
            };

            let tags_json = to_json_str(&area_tags)?;
            let old_weight = cur.size.weight() as i32;
            let new_weight = size.weight() as i32;

            tx.execute(
                "UPDATE tasks SET
                    title = ?2, description = ?3, priority = ?4, size = ?5, size_weight = ?6,
                    epic_id = ?7, milestone_id = ?8, area_tags_json = ?9,
                    assignee_principal_id = ?10, branch = ?11, commit_sha = ?12, pr_url = ?13,
                    no_commit = ?14, status_msg = ?15, version = version + 1, updated_at_ms = ?16
                 WHERE id = ?1",
                params![
                    id.0,
                    title,
                    description,
                    priority as i64,
                    size.as_str(),
                    new_weight,
                    epic_id.as_ref().map(|e| e.0.as_str()),
                    milestone_id.as_ref().map(|m| m.0.as_str()),
                    tags_json,
                    assignee.as_ref().map(|p| p.0.as_str()),
                    branch.as_deref(),
                    commit_sha.as_deref(),
                    pr_url.as_deref(),
                    if no_commit { 1i64 } else { 0i64 },
                    status_msg.as_deref(),
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;

            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                "task.updated",
                Some("task"),
                Some(&id.0),
                &json!({
                    "code": cur.code,
                    "title": title,
                    "size": size.as_str(),
                    "priority": priority,
                    "status_msg": status_msg,
                }),
                now_ms,
            )?;

            if cur.parent_task_id.is_none()
                && cur.status != TaskStatus::Cancelled
                && new_weight != old_weight
            {
                let delta_total = new_weight - old_weight;
                let delta_done = if cur.status == TaskStatus::Done {
                    delta_total
                } else {
                    0
                };
                let ms_id = resolve_task_milestone_id(tx, milestone_id.as_ref(), epic_id.as_ref())?;
                append_scope_ledger(
                    tx,
                    &cur.project_id,
                    ms_id.as_ref(),
                    epic_id.as_ref(),
                    id,
                    delta_total,
                    delta_done,
                    ScopeLedgerReason::Resized,
                    seq,
                    now_ms,
                )?;
            }

            let updated = tx
                .query_row("SELECT * FROM tasks WHERE id = ?1", [&id.0], row_to_task)
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&task.project_id, seq);
        Ok(task)
    }

    fn transition_task(
        &self,
        actor: &ActorContext,
        id: &TaskId,
        transition: TaskTransition,
        expected_version: Option<i64>,
    ) -> StorageResult<Task> {
        let now_ms = clock::now_ms();
        let (task, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row("SELECT * FROM tasks WHERE id = ?1", [&id.0], row_to_task)
                .map_err(map_sql_err)?;
            if let Some(exp) = expected_version
                && cur.version != exp
            {
                return Err(StorageError::VersionConflict {
                    expected: exp,
                    actual: cur.version,
                });
            }

            let (new_status, new_pct, status_msg, stall_reason, stall_q, stall_kind, ev_kind) =
                match transition {
                    TaskTransition::Start => {
                        check_not_paused(tx, &cur.project_id)?;
                        (
                            TaskStatus::InProgress,
                            cur.pct.min(99),
                            cur.status_msg.clone(),
                            None,
                            None,
                            None,
                            "task.started",
                        )
                    }
                    TaskTransition::Progress { pct, msg } => {
                        let clamped = pct.min(99);
                        let st = if cur.status == TaskStatus::Defined {
                            TaskStatus::InProgress
                        } else if cur.status == TaskStatus::Done {
                            return Err(StorageError::Validation(
                                "cannot record progress on a completed task; reopen first".into(),
                            ));
                        } else {
                            cur.status
                        };
                        (
                            st,
                            clamped,
                            Some(msg),
                            cur.stall_reason.clone(),
                            cur.stall_question_id.clone(),
                            None,
                            "task.progress",
                        )
                    }
                    TaskTransition::EnterReview { msg } => (
                        TaskStatus::InReview,
                        cur.pct.clamp(90, 99),
                        msg.or(cur.status_msg.clone()),
                        None,
                        None,
                        None,
                        "task.in_review",
                    ),
                    TaskTransition::Stall {
                        reason,
                        question_id,
                        stall_kind,
                    } => (
                        TaskStatus::Stalled,
                        cur.pct.min(99),
                        cur.status_msg.clone(),
                        Some(reason),
                        question_id,
                        stall_kind,
                        "task.stalled",
                    ),
                    TaskTransition::Resume { msg } => {
                        check_not_paused(tx, &cur.project_id)?;
                        (
                            TaskStatus::InProgress,
                            cur.pct.min(99),
                            msg.or(cur.status_msg.clone()),
                            None,
                            None,
                            None,
                            "task.resumed",
                        )
                    }
                    TaskTransition::Fail { reason } => (
                        TaskStatus::Failed,
                        cur.pct.min(99),
                        Some(reason),
                        None,
                        None,
                        None,
                        "task.failed",
                    ),
                    TaskTransition::Cancel { reason } => (
                        TaskStatus::Cancelled,
                        cur.pct.min(99),
                        Some(reason),
                        None,
                        None,
                        None,
                        "task.cancelled",
                    ),
                    TaskTransition::Reopen => (
                        TaskStatus::Defined,
                        0,
                        None,
                        None,
                        None,
                        None,
                        "task.reopened",
                    ),
                };

            let review_cycle =
                if new_status == TaskStatus::InReview && cur.status != TaskStatus::InReview {
                    cur.review_cycle + 1
                } else {
                    cur.review_cycle
                };
            let completed_at: Option<i64> = if new_status == TaskStatus::Done {
                Some(now_ms)
            } else {
                None
            };
            let new_assignee: Option<String> = match new_status {
                TaskStatus::InProgress => cur
                    .assignee_principal_id
                    .as_ref()
                    .map(|p| p.0.clone())
                    .or_else(|| Some(actor.actor_principal_id.0.clone())),
                TaskStatus::Defined => None,
                TaskStatus::Stalled
                | TaskStatus::Cancelled
                | TaskStatus::Failed
                | TaskStatus::InReview
                | TaskStatus::Done => cur.assignee_principal_id.as_ref().map(|p| p.0.clone()),
            };

            tx.execute(
                "UPDATE tasks SET
                    status = ?2, pct = ?3, status_msg = ?4,
                    stall_reason = ?5, stall_question_id = ?6,
                    review_cycle = ?7, completed_at_ms = ?8,
                    assignee_principal_id = ?10,
                    version = version + 1, updated_at_ms = ?9
                 WHERE id = ?1",
                params![
                    id.0,
                    new_status.as_str(),
                    new_pct as i64,
                    status_msg.as_deref(),
                    stall_reason.as_deref(),
                    stall_q.as_ref().map(|q| q.0.as_str()),
                    review_cycle as i64,
                    completed_at,
                    now_ms,
                    new_assignee.as_deref(),
                ],
            )
            .map_err(map_sql_err)?;

            if new_status != cur.status {
                record_status_span(
                    tx,
                    &cur.project_id,
                    id,
                    new_status,
                    stall_kind.as_deref(),
                    stall_q.as_ref(),
                    actor,
                    now_ms,
                )?;
            }

            if matches!(
                new_status,
                TaskStatus::Defined
                    | TaskStatus::Stalled
                    | TaskStatus::Cancelled
                    | TaskStatus::Failed
            ) {
                tx.execute("DELETE FROM task_leases WHERE task_id = ?1", [&id.0])
                    .map_err(map_sql_err)?;
            }

            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                ev_kind,
                Some("task"),
                Some(&id.0),
                &json!({
                    "code": cur.code,
                    "from": cur.status.as_str(),
                    "to": new_status.as_str(),
                    "pct": new_pct,
                    "msg": status_msg,
                    "stall_reason": stall_reason,
                }),
                now_ms,
            )?;

            if cur.parent_task_id.is_none() {
                let w = cur.size.weight() as i32;
                let ms_id =
                    resolve_task_milestone_id(tx, cur.milestone_id.as_ref(), cur.epic_id.as_ref())?;
                if new_status == TaskStatus::Cancelled && cur.status != TaskStatus::Cancelled {
                    let delta_done = if cur.status == TaskStatus::Done {
                        -w
                    } else {
                        0
                    };
                    append_scope_ledger(
                        tx,
                        &cur.project_id,
                        ms_id.as_ref(),
                        cur.epic_id.as_ref(),
                        id,
                        -w,
                        delta_done,
                        ScopeLedgerReason::Cancelled,
                        seq,
                        now_ms,
                    )?;
                } else if new_status == TaskStatus::Defined && cur.status == TaskStatus::Done {
                    append_scope_ledger(
                        tx,
                        &cur.project_id,
                        ms_id.as_ref(),
                        cur.epic_id.as_ref(),
                        id,
                        0,
                        -w,
                        ScopeLedgerReason::Reopened,
                        seq,
                        now_ms,
                    )?;
                } else if new_status == TaskStatus::Defined && cur.status == TaskStatus::Cancelled {
                    append_scope_ledger(
                        tx,
                        &cur.project_id,
                        ms_id.as_ref(),
                        cur.epic_id.as_ref(),
                        id,
                        w,
                        0,
                        ScopeLedgerReason::Reopened,
                        seq,
                        now_ms,
                    )?;
                }
            }

            let updated = tx
                .query_row("SELECT * FROM tasks WHERE id = ?1", [&id.0], row_to_task)
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&task.project_id, seq);
        Ok(task)
    }

    fn complete_task(
        &self,
        actor: &ActorContext,
        id: &TaskId,
        msg: Option<String>,
        force: bool,
    ) -> StorageResult<Task> {
        let now_ms = clock::now_ms();
        let (task, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row("SELECT * FROM tasks WHERE id = ?1", [&id.0], row_to_task)
                .map_err(map_sql_err)?;
            if !force {
                let mut st = tx
                    .prepare("SELECT code FROM tasks WHERE parent_task_id = ?1 AND deleted_at_ms IS NULL AND status NOT IN ('done', 'cancelled')")
                    .map_err(map_sql_err)?;
                let open: Vec<String> = st
                    .query_map([&id.0], |r| r.get(0))
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?;
                if !open.is_empty() {
                    return Err(StorageError::UnfinishedChildren(open));
                }
            }

            tx.execute(
                "UPDATE tasks SET
                    status = 'done', pct = 100, status_msg = COALESCE(?2, status_msg),
                    stall_reason = NULL, stall_question_id = NULL,
                    completed_at_ms = ?3, version = version + 1, updated_at_ms = ?3
                 WHERE id = ?1",
                params![id.0, msg.as_deref(), now_ms],
            )
            .map_err(map_sql_err)?;
            tx.execute("DELETE FROM task_leases WHERE task_id = ?1", [&id.0])
                .map_err(map_sql_err)?;

            record_status_span(
                tx,
                &cur.project_id,
                id,
                TaskStatus::Done,
                None,
                None,
                actor,
                now_ms,
            )?;

            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                "task.done",
                Some("task"),
                Some(&id.0),
                &json!({ "code": cur.code, "msg": msg, "force": force }),
                now_ms,
            )?;

            if cur.parent_task_id.is_none() && cur.status != TaskStatus::Done {
                let w = cur.size.weight() as i32;
                let delta_total = if cur.status == TaskStatus::Cancelled { w } else { 0 };
                let ms_id =
                    resolve_task_milestone_id(tx, cur.milestone_id.as_ref(), cur.epic_id.as_ref())?;
                append_scope_ledger(
                    tx,
                    &cur.project_id,
                    ms_id.as_ref(),
                    cur.epic_id.as_ref(),
                    id,
                    delta_total,
                    w,
                    ScopeLedgerReason::Completed,
                    seq,
                    now_ms,
                )?;
            }

            let updated = tx
                .query_row("SELECT * FROM tasks WHERE id = ?1", [&id.0], row_to_task)
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&task.project_id, seq);
        Ok(task)
    }

    fn soft_delete_task(
        &self,
        actor: &ActorContext,
        id: &TaskId,
        reason: Option<String>,
    ) -> StorageResult<()> {
        let now_ms = clock::now_ms();
        let (pid, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row("SELECT * FROM tasks WHERE id = ?1", [&id.0], row_to_task)
                .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE tasks SET deleted_at_ms = ?2, version = version + 1, updated_at_ms = ?2 WHERE id = ?1 OR parent_task_id = ?1",
                params![id.0, now_ms],
            )
            .map_err(map_sql_err)?;
            tx.execute("DELETE FROM task_leases WHERE task_id = ?1", [&id.0])
                .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                "task.deleted",
                Some("task"),
                Some(&id.0),
                &json!({ "code": cur.code, "reason": reason }),
                now_ms,
            )?;
            if cur.parent_task_id.is_none() && cur.status != TaskStatus::Cancelled {
                let w = cur.size.weight() as i32;
                let delta_done = if cur.status == TaskStatus::Done { -w } else { 0 };
                let ms_id =
                    resolve_task_milestone_id(tx, cur.milestone_id.as_ref(), cur.epic_id.as_ref())?;
                append_scope_ledger(
                    tx,
                    &cur.project_id,
                    ms_id.as_ref(),
                    cur.epic_id.as_ref(),
                    id,
                    -w,
                    delta_done,
                    ScopeLedgerReason::Deleted,
                    seq,
                    now_ms,
                )?;
            }
            Ok((cur.project_id, seq))
        })?;
        self.inner.hub.notify(&pid, seq);
        Ok(())
    }

    fn add_dependency(
        &self,
        actor: &ActorContext,
        task_id: &TaskId,
        depends_on_task_id: &TaskId,
    ) -> StorageResult<TaskDependency> {
        if task_id == depends_on_task_id {
            return Err(StorageError::CycleDetected);
        }
        let now_ms = clock::now_ms();
        let (dep, seq) = self.inner.pool.write_tx(|tx| {
            let t1 = tx
                .query_row("SELECT * FROM tasks WHERE id = ?1", [&task_id.0], row_to_task)
                .map_err(map_sql_err)?;
            let t2 = tx
                .query_row("SELECT * FROM tasks WHERE id = ?1", [&depends_on_task_id.0], row_to_task)
                .map_err(map_sql_err)?;
            if t1.project_id != t2.project_id {
                return Err(StorageError::Validation(
                    "dependencies must be within the same project".into(),
                ));
            }
            // Adding task_id -> depends_on creates a cycle iff depends_on can already reach task_id
            if has_path(tx, depends_on_task_id, task_id)? {
                return Err(StorageError::CycleDetected);
            }
            tx.execute(
                "INSERT INTO task_dependencies (project_id, task_id, depends_on_task_id, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![t1.project_id.0, task_id.0, depends_on_task_id.0, now_ms],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &t1.project_id,
                actor,
                "task.dependency_added",
                Some("task"),
                Some(&task_id.0),
                &json!({ "task": t1.code, "depends_on": t2.code }),
                now_ms,
            )?;
            Ok((
                TaskDependency {
                    project_id: t1.project_id,
                    task_id: task_id.clone(),
                    depends_on_task_id: depends_on_task_id.clone(),
                    created_at_ms: now_ms,
                },
                seq,
            ))
        })?;
        self.inner.hub.notify(&dep.project_id, seq);
        Ok(dep)
    }

    fn remove_dependency(
        &self,
        actor: &ActorContext,
        task_id: &TaskId,
        depends_on_task_id: &TaskId,
    ) -> StorageResult<()> {
        let now_ms = clock::now_ms();
        let (pid, seq) = self.inner.pool.write_tx(|tx| {
            let t1 = tx
                .query_row(
                    "SELECT * FROM tasks WHERE id = ?1",
                    [&task_id.0],
                    row_to_task,
                )
                .map_err(map_sql_err)?;
            tx.execute(
                "DELETE FROM task_dependencies WHERE task_id = ?1 AND depends_on_task_id = ?2",
                params![task_id.0, depends_on_task_id.0],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &t1.project_id,
                actor,
                "task.dependency_removed",
                Some("task"),
                Some(&task_id.0),
                &json!({ "depends_on_task_id": depends_on_task_id.0 }),
                now_ms,
            )?;
            Ok((t1.project_id, seq))
        })?;
        self.inner.hub.notify(&pid, seq);
        Ok(())
    }

    fn list_dependencies(&self, project_id: &ProjectId) -> StorageResult<Vec<TaskDependency>> {
        self.inner.pool.read(|conn| {
            let mut stmt = conn
                .prepare("SELECT * FROM task_dependencies WHERE project_id = ?1 ORDER BY created_at_ms ASC")
                .map_err(map_sql_err)?;
            let out = stmt
                .query_map([&project_id.0], row_to_dep)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn claim_task(&self, actor: &ActorContext, req: ClaimRequest) -> StorageResult<ClaimOutcome> {
        let now_ms = clock::now_ms();
        let ttl_ms = req.lease_ttl_secs.max(10) * 1_000;
        let expires_at_ms = now_ms + ttl_ms;

        let (outcome, maybe_seq) = self.inner.pool.write_tx(|tx| {
            check_not_paused(tx, &req.project_id)?;

            let task = tx
                .query_row(
                    "SELECT * FROM tasks WHERE id = ?1 AND project_id = ?2 AND deleted_at_ms IS NULL",
                    params![req.task_id.0, req.project_id.0],
                    row_to_task,
                )
                .map_err(map_sql_err)?;

            // Check existing unexpired lease
            if let Some(existing) = tx
                .query_row(
                    "SELECT * FROM task_leases WHERE task_id = ?1",
                    [&req.task_id.0],
                    row_to_lease,
                )
                .optional()
                .map_err(map_sql_err)?
                && existing.expires_at_ms > now_ms
                && !req.force
            {
                return Ok((
                    ClaimOutcome::AlreadyClaimed {
                        holder: existing.holder_principal_id,
                        expires_at_ms: existing.expires_at_ms,
                    },
                    None,
                ));
            }

            if !matches!(
                task.status,
                TaskStatus::Defined | TaskStatus::Stalled | TaskStatus::InProgress
            ) {
                return Err(StorageError::Validation(format!(
                    "cannot claim task in status {}",
                    task.status.as_str()
                )));
            }

            // Check unmet dependencies
            let blocking_ids: Vec<TaskId> = {
                let mut st = tx
                    .prepare(
                        "SELECT d.depends_on_task_id
                         FROM task_dependencies d
                         JOIN tasks t ON t.id = d.depends_on_task_id
                         WHERE d.task_id = ?1 AND t.deleted_at_ms IS NULL AND t.status != 'done'",
                    )
                    .map_err(map_sql_err)?;
                st.query_map([&req.task_id.0], |r| Ok(TaskId(r.get(0)?)))
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            if !blocking_ids.is_empty() {
                return Ok((ClaimOutcome::DependenciesUnmet { blocking_ids }, None));
            }

            // Check actor concurrency cap
            if let Some(max_c) = req.max_concurrent {
                let active: i64 = tx
                    .query_row(
                        "SELECT COUNT(*) FROM task_leases
                         WHERE project_id = ?1 AND holder_principal_id = ?2 AND expires_at_ms > ?3 AND task_id != ?4",
                        params![
                            req.project_id.0,
                            actor.actor_principal_id.0,
                            now_ms,
                            req.task_id.0
                        ],
                        |r| r.get(0),
                    )
                    .map_err(map_sql_err)?;
                if active as u32 >= max_c {
                    return Ok((
                        ClaimOutcome::ConcurrencyLimit {
                            active: active as u32,
                            max: max_c,
                        },
                        None,
                    ));
                }
            }

            let lease_token = format!("lse_{}", ulid::Ulid::new());
            tx.execute(
                "INSERT INTO task_leases (
                    task_id, project_id, holder_principal_id, credential_id, lease_token,
                    branch, worktree_path, acquired_at_ms, renewed_at_ms, expires_at_ms, version
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9, 1)
                 ON CONFLICT(task_id) DO UPDATE SET
                    holder_principal_id = excluded.holder_principal_id,
                    credential_id = excluded.credential_id,
                    lease_token = excluded.lease_token,
                    branch = COALESCE(excluded.branch, task_leases.branch),
                    worktree_path = COALESCE(excluded.worktree_path, task_leases.worktree_path),
                    acquired_at_ms = excluded.acquired_at_ms,
                    renewed_at_ms = excluded.renewed_at_ms,
                    expires_at_ms = excluded.expires_at_ms,
                    version = task_leases.version + 1",
                params![
                    req.task_id.0,
                    req.project_id.0,
                    actor.actor_principal_id.0,
                    actor.credential_id.as_deref(),
                    lease_token,
                    req.branch.as_deref(),
                    req.worktree_path.as_deref(),
                    now_ms,
                    expires_at_ms,
                ],
            )
            .map_err(map_sql_err)?;

            tx.execute(
                "UPDATE tasks SET
                    status = 'in_progress',
                    assignee_principal_id = ?2,
                    branch = COALESCE(?3, branch),
                    stall_reason = NULL,
                    stall_question_id = NULL,
                    version = version + 1,
                    updated_at_ms = ?4
                 WHERE id = ?1",
                params![
                    req.task_id.0,
                    actor.actor_principal_id.0,
                    req.branch.as_deref(),
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;

            record_status_span(
                tx,
                &req.project_id,
                &req.task_id,
                TaskStatus::InProgress,
                None,
                None,
                actor,
                now_ms,
            )?;

            let seq = append_event(
                tx,
                &req.project_id,
                actor,
                "task.claimed",
                Some("task"),
                Some(&req.task_id.0),
                &json!({ "code": task.code, "holder": actor.actor_principal_id.0, "expires_at_ms": expires_at_ms }),
                now_ms,
            )?;

            let updated_task = tx
                .query_row("SELECT * FROM tasks WHERE id = ?1", [&req.task_id.0], row_to_task)
                .map_err(map_sql_err)?;
            let lease = tx
                .query_row("SELECT * FROM task_leases WHERE task_id = ?1", [&req.task_id.0], row_to_lease)
                .map_err(map_sql_err)?;
            Ok((
                ClaimOutcome::Claimed {
                    task: Box::new(updated_task),
                    lease,
                },
                Some(seq),
            ))
        })?;

        if let Some(seq) = maybe_seq {
            self.inner.hub.notify(&req.project_id, seq);
        }
        Ok(outcome)
    }

    fn renew_lease(
        &self,
        actor: &ActorContext,
        task_id: &TaskId,
        lease_token: &str,
        ttl_secs: i64,
    ) -> StorageResult<TaskLease> {
        let now_ms = clock::now_ms();
        let expires_at_ms = now_ms + ttl_secs.max(10) * 1_000;
        self.inner.pool.write_tx(|tx| {
            let rows = tx
                .execute(
                    "UPDATE task_leases SET renewed_at_ms = ?3, expires_at_ms = ?4, version = version + 1
                     WHERE task_id = ?1 AND lease_token = ?2 AND holder_principal_id = ?5",
                    params![
                        task_id.0,
                        lease_token,
                        now_ms,
                        expires_at_ms,
                        actor.actor_principal_id.0,
                    ],
                )
                .map_err(map_sql_err)?;
            if rows == 0 {
                return Err(StorageError::LeaseMismatch);
            }
            tx.query_row("SELECT * FROM task_leases WHERE task_id = ?1", [&task_id.0], row_to_lease)
                .map_err(map_sql_err)
        })
    }

    fn release_lease(
        &self,
        actor: &ActorContext,
        task_id: &TaskId,
        lease_token: &str,
        target_status: TaskStatus,
        note: Option<String>,
    ) -> StorageResult<Task> {
        if !matches!(target_status, TaskStatus::Defined | TaskStatus::Stalled) {
            return Err(StorageError::Validation(
                "release_lease target_status must be defined or stalled".into(),
            ));
        }
        let now_ms = clock::now_ms();
        let (task, seq) = self.inner.pool.write_tx(|tx| {
            let lease = tx
                .query_row("SELECT * FROM task_leases WHERE task_id = ?1", [&task_id.0], row_to_lease)
                .optional()
                .map_err(map_sql_err)?
                .ok_or(StorageError::LeaseMismatch)?;
            if lease.lease_token != lease_token || lease.holder_principal_id != actor.actor_principal_id {
                return Err(StorageError::LeaseMismatch);
            }
            tx.execute("DELETE FROM task_leases WHERE task_id = ?1", [&task_id.0])
                .map_err(map_sql_err)?;

            let pct_sql = if target_status == TaskStatus::Defined { 0 } else { 1 };
            if pct_sql == 0 {
                tx.execute(
                    "UPDATE tasks SET status = 'defined', pct = 0, status_msg = COALESCE(?2, status_msg),
                     assignee_principal_id = NULL,
                     version = version + 1, updated_at_ms = ?3 WHERE id = ?1",
                    params![task_id.0, note.as_deref(), now_ms],
                )
                .map_err(map_sql_err)?;
            } else {
                tx.execute(
                    "UPDATE tasks SET status = 'stalled', stall_reason = COALESCE(?2, stall_reason),
                     assignee_principal_id = NULL,
                     version = version + 1, updated_at_ms = ?3 WHERE id = ?1",
                    params![task_id.0, note.as_deref(), now_ms],
                )
                .map_err(map_sql_err)?;
            }

            record_status_span(
                tx,
                &lease.project_id,
                task_id,
                target_status,
                if target_status == TaskStatus::Stalled {
                    Some("released")
                } else {
                    None
                },
                None,
                actor,
                now_ms,
            )?;

            let seq = append_event(
                tx,
                &lease.project_id,
                actor,
                "task.lease_released",
                Some("task"),
                Some(&task_id.0),
                &json!({ "target_status": target_status.as_str(), "note": note }),
                now_ms,
            )?;
            let updated = tx
                .query_row("SELECT * FROM tasks WHERE id = ?1", [&task_id.0], row_to_task)
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&task.project_id, seq);
        Ok(task)
    }

    fn reap_expired_leases(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        now_ms: i64,
    ) -> StorageResult<Vec<TaskId>> {
        let (reaped, last_seq) = self.inner.pool.write_tx(|tx| {
            let expired: Vec<TaskLease> = {
                let mut st = tx
                    .prepare(
                        "SELECT * FROM task_leases WHERE project_id = ?1 AND expires_at_ms <= ?2",
                    )
                    .map_err(map_sql_err)?;
                st.query_map(params![project_id.0, now_ms], row_to_lease)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let mut ids = Vec::new();
            let mut last_seq = None;
            for lease in expired {
                tx.execute(
                    "DELETE FROM task_leases WHERE task_id = ?1",
                    [&lease.task_id.0],
                )
                .map_err(map_sql_err)?;
                tx.execute(
                    "UPDATE tasks SET status = 'stalled', stall_reason = 'lease expired',
                     assignee_principal_id = NULL,
                     version = version + 1, updated_at_ms = ?2
                     WHERE id = ?1 AND status = 'in_progress'",
                    params![lease.task_id.0, now_ms],
                )
                .map_err(map_sql_err)?;
                record_status_span(
                    tx,
                    project_id,
                    &lease.task_id,
                    TaskStatus::Stalled,
                    Some("lease_expired"),
                    None,
                    actor,
                    now_ms,
                )?;
                let seq = append_event(
                    tx,
                    project_id,
                    actor,
                    "task.lease_expired",
                    Some("task"),
                    Some(&lease.task_id.0),
                    &json!({ "last_holder": lease.holder_principal_id.0 }),
                    now_ms,
                )?;
                last_seq = Some(seq);
                ids.push(lease.task_id);
            }
            Ok((ids, last_seq))
        })?;
        if let Some(seq) = last_seq {
            self.inner.hub.notify(project_id, seq);
        }
        Ok(reaped)
    }

    fn list_active_leases(
        &self,
        project_id: &ProjectId,
        now_ms: i64,
    ) -> StorageResult<Vec<TaskLease>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare("SELECT * FROM task_leases WHERE project_id = ?1 AND expires_at_ms > ?2 ORDER BY acquired_at_ms ASC")
                .map_err(map_sql_err)?;
            let out = st
                .query_map(params![project_id.0, now_ms], row_to_lease)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn list_state_spans(&self, project_id: &ProjectId) -> StorageResult<Vec<TaskStateSpan>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare("SELECT * FROM task_state_spans WHERE project_id = ?1 ORDER BY started_at_ms ASC")
                .map_err(map_sql_err)?;
            let out = st
                .query_map([&project_id.0], row_to_span)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn list_scope_ledger(
        &self,
        project_id: &ProjectId,
        milestone_id: Option<&MilestoneId>,
    ) -> StorageResult<Vec<ScopeLedgerEntry>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM scope_ledger
                     WHERE project_id = ?1 AND (?2 IS NULL OR milestone_id = ?2)
                     ORDER BY created_at_ms ASC, event_seq ASC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map(
                    params![project_id.0, milestone_id.map(|m| m.0.as_str())],
                    row_to_scope_ledger,
                )
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn list_completed_samples(
        &self,
        project_id: &ProjectId,
        limit: usize,
    ) -> StorageResult<Vec<CompletedSample>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT id, size, active_ms_accum, completed_at_ms
                     FROM tasks
                     WHERE project_id = ?1
                       AND status = 'done'
                       AND deleted_at_ms IS NULL
                       AND active_ms_accum > 0
                       AND completed_at_ms IS NOT NULL
                       AND NOT EXISTS (
                           SELECT 1 FROM tasks sub
                           WHERE sub.parent_task_id = tasks.id AND sub.deleted_at_ms IS NULL
                       )
                     ORDER BY completed_at_ms DESC
                     LIMIT ?2",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map(params![project_id.0, limit as i64], |r| {
                    let size_s: String = r.get(1)?;
                    let size: TaskSize = crate::helpers::parse_enum(&size_s)?;
                    Ok(CompletedSample {
                        task_id: TaskId(r.get(0)?),
                        size,
                        active_ms: r.get(2)?,
                        completed_at_ms: r.get(3)?,
                    })
                })
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }
}

#[allow(dead_code)]
fn _assert_principal_id(_: &PrincipalId) {}
