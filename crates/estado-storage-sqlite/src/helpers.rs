//! Shared row mappers, event insertion, state-span accounting, and JSON helpers.

use crate::pool::map_sql_err;
use estado_core::domain::{
    ActorContext, Approval, ContextCapsule, Decision, Epic, EventEnvelope, Message, Milestone,
    PickHistoryEntry, Principal, Project, Question, Room, ScopeLedgerEntry, ScopeLedgerReason,
    Task, TaskDependency, TaskLease, TaskStateSpan, TaskStatus, Thread, ThreadSubscription,
    is_blocking_question_priority,
};
use estado_core::error::{StorageError, StorageResult};
use estado_core::ids::{
    ApprovalId, CapsuleId, DecisionId, EpicId, EventId, MessageId, MilestoneId, PrincipalId,
    ProjectId, QuestionId, RoomId, TaskId, ThreadId,
};
use rusqlite::{OptionalExtension, Row, Transaction, params};
use serde_json::Value;
use std::str::FromStr;

pub fn parse_enum<T: FromStr<Err = String>>(s: &str) -> rusqlite::Result<T> {
    s.parse::<T>().map_err(|msg| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, msg)),
        )
    })
}

pub fn parse_json_vec(s: &str) -> rusqlite::Result<Vec<String>> {
    serde_json::from_str(s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

pub fn to_json_str<T: serde::Serialize>(v: &T) -> StorageResult<String> {
    serde_json::to_string(v).map_err(|e| StorageError::Backend(e.to_string()))
}

/// Atomically allocate the next per-project monotone `seq` and insert an `events` row.
#[allow(clippy::too_many_arguments)]
pub fn append_event(
    tx: &Transaction<'_>,
    project_id: &ProjectId,
    actor: &ActorContext,
    kind: &str,
    entity_kind: Option<&str>,
    entity_id: Option<&str>,
    payload: &Value,
    now_ms: i64,
) -> StorageResult<i64> {
    let seq: i64 = tx
        .query_row(
            "UPDATE projects SET next_seq = next_seq + 1, updated_at_ms = ?2 WHERE id = ?1 RETURNING next_seq",
            params![project_id.0, now_ms],
            |r| r.get(0),
        )
        .map_err(map_sql_err)?;
    let eid = EventId::new();
    let payload_json = to_json_str(payload)?;
    tx.execute(
        "INSERT INTO events (
            id, project_id, seq, kind, entity_kind, entity_id,
            actor_principal_id, owner_principal_id, credential_id, origin_connector_id,
            payload_json, created_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10, ?11)",
        params![
            eid.0,
            project_id.0,
            seq,
            kind,
            entity_kind,
            entity_id,
            actor.actor_principal_id.0,
            actor.owner_principal_id.as_ref().map(|p| p.0.as_str()),
            actor.credential_id.as_deref(),
            payload_json,
            now_ms,
        ],
    )
    .map_err(map_sql_err)?;
    Ok(seq)
}

/// Close any currently open `task_state_spans` row for `task_id`, returning `(status, duration_ms)`.
pub fn close_open_span(
    tx: &Transaction<'_>,
    task_id: &TaskId,
    now_ms: i64,
) -> StorageResult<Option<(TaskStatus, i64)>> {
    let open: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT id, status, started_at_ms FROM task_state_spans WHERE task_id = ?1 AND ended_at_ms IS NULL LIMIT 1",
            [&task_id.0],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(map_sql_err)?;

    let Some((span_id, status_str, started_at_ms)) = open else {
        return Ok(None);
    };
    let status = status_str
        .parse::<TaskStatus>()
        .map_err(StorageError::Backend)?;
    let dur = (now_ms - started_at_ms).max(0);
    tx.execute(
        "UPDATE task_state_spans SET ended_at_ms = ?2 WHERE id = ?1",
        params![span_id, now_ms],
    )
    .map_err(map_sql_err)?;
    Ok(Some((status, dur)))
}

/// Open a new `task_state_spans` row (and accumulate active/blocked durations onto `tasks` when closing previous span).
#[allow(clippy::too_many_arguments)]
pub fn record_status_span(
    tx: &Transaction<'_>,
    project_id: &ProjectId,
    task_id: &TaskId,
    new_status: TaskStatus,
    stall_kind: Option<&str>,
    stall_question_id: Option<&QuestionId>,
    actor: &ActorContext,
    now_ms: i64,
) -> StorageResult<()> {
    if let Some((prev_status, dur_ms)) = close_open_span(tx, task_id, now_ms)? {
        if prev_status == TaskStatus::InProgress && dur_ms > 0 {
            tx.execute(
                "UPDATE tasks SET active_ms_accum = active_ms_accum + ?2 WHERE id = ?1",
                params![task_id.0, dur_ms],
            )
            .map_err(map_sql_err)?;
        } else if prev_status == TaskStatus::Stalled && dur_ms > 0 {
            tx.execute(
                "UPDATE tasks SET blocked_ms_accum = blocked_ms_accum + ?2 WHERE id = ?1",
                params![task_id.0, dur_ms],
            )
            .map_err(map_sql_err)?;
        }
    }
    if !new_status.is_terminal() {
        let span_id = format!("spn_{}", ulid::Ulid::new());
        tx.execute(
            "INSERT INTO task_state_spans (
                id, project_id, task_id, status, stall_kind, stall_question_id,
                actor_principal_id, started_at_ms, ended_at_ms
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)",
            params![
                span_id,
                project_id.0,
                task_id.0,
                new_status.as_str(),
                stall_kind,
                stall_question_id.map(|q| q.0.as_str()),
                actor.actor_principal_id.0,
                now_ms,
            ],
        )
        .map_err(map_sql_err)?;
    }
    Ok(())
}

/// Resolve the effective milestone_id for a task (its own `milestone_id`, or its epic's `milestone_id`).
pub fn resolve_task_milestone_id(
    tx: &Transaction<'_>,
    task_milestone_id: Option<&MilestoneId>,
    epic_id: Option<&EpicId>,
) -> StorageResult<Option<MilestoneId>> {
    if let Some(m) = task_milestone_id {
        return Ok(Some(m.clone()));
    }
    if let Some(e) = epic_id {
        let m: Option<String> = tx
            .query_row(
                "SELECT milestone_id FROM epics WHERE id = ?1",
                [&e.0],
                |r| r.get(0),
            )
            .optional()
            .map_err(map_sql_err)?
            .flatten();
        return Ok(m.map(MilestoneId));
    }
    Ok(None)
}

#[allow(clippy::too_many_arguments)]
pub fn append_scope_ledger(
    tx: &Transaction<'_>,
    project_id: &ProjectId,
    milestone_id: Option<&MilestoneId>,
    epic_id: Option<&EpicId>,
    task_id: &TaskId,
    delta_total_weight: i32,
    delta_done_weight: i32,
    reason: ScopeLedgerReason,
    event_seq: i64,
    now_ms: i64,
) -> StorageResult<()> {
    if delta_total_weight == 0 && delta_done_weight == 0 {
        return Ok(());
    }
    let id = format!("slg_{}", ulid::Ulid::new());
    tx.execute(
        "INSERT INTO scope_ledger (
            id, project_id, milestone_id, epic_id, task_id,
            delta_total_weight, delta_done_weight, reason, event_seq, created_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            id,
            project_id.0,
            milestone_id.map(|m| m.0.as_str()),
            epic_id.map(|e| e.0.as_str()),
            task_id.0,
            delta_total_weight,
            delta_done_weight,
            reason.as_str(),
            event_seq,
            now_ms,
        ],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Row Mappers
// ---------------------------------------------------------------------------

pub fn row_to_principal(r: &Row<'_>) -> rusqlite::Result<Principal> {
    let kind_s: String = r.get("kind")?;
    let owner: Option<String> = r.get("owner_principal_id")?;
    let active: i64 = r.get("active")?;
    Ok(Principal {
        id: PrincipalId(r.get("id")?),
        kind: parse_enum(&kind_s)?,
        handle: r.get("handle")?,
        display_name: r.get("display_name")?,
        owner_principal_id: owner.map(PrincipalId),
        color: r.get("color")?,
        active: active != 0,
        created_at_ms: r.get("created_at_ms")?,
        updated_at_ms: r.get("updated_at_ms")?,
    })
}

pub fn row_to_project(r: &Row<'_>) -> rusqlite::Result<Project> {
    let cm: String = r.get("code_mode")?;
    let tp: String = r.get("inbound_trust_policy")?;
    let paused: i64 = r.get("paused")?;
    let retries: i64 = r.get("max_gate_retries")?;
    Ok(Project {
        id: ProjectId(r.get("id")?),
        slug: r.get("slug")?,
        name: r.get("name")?,
        description: r.get("description")?,
        root_path: r.get("root_path")?,
        git_remote: r.get("git_remote")?,
        code_mode: parse_enum(&cm)?,
        paused: paused != 0,
        paused_reason: r.get("paused_reason")?,
        paused_at_ms: r.get("paused_at_ms")?,
        patrol_interval_secs: r.get("patrol_interval_secs")?,
        inbound_trust_policy: parse_enum(&tp)?,
        max_gate_retries: retries as u32,
        version: r.get("version")?,
        created_at_ms: r.get("created_at_ms")?,
        updated_at_ms: r.get("updated_at_ms")?,
    })
}

pub fn row_to_milestone(r: &Row<'_>) -> rusqlite::Result<Milestone> {
    let status_s: String = r.get("status")?;
    let num: i64 = r.get("num")?;
    Ok(Milestone {
        id: MilestoneId(r.get("id")?),
        project_id: ProjectId(r.get("project_id")?),
        num: num as u32,
        slug: r.get("slug")?,
        title: r.get("title")?,
        description: r.get("description")?,
        target_date: r.get("target_date")?,
        status: parse_enum(&status_s)?,
        sort_order: r.get("sort_order")?,
        version: r.get("version")?,
        created_at_ms: r.get("created_at_ms")?,
        updated_at_ms: r.get("updated_at_ms")?,
        closed_at_ms: r.get("closed_at_ms")?,
    })
}

pub fn row_to_epic(r: &Row<'_>) -> rusqlite::Result<Epic> {
    let status_s: String = r.get("status")?;
    let num: i64 = r.get("num")?;
    let prio: i64 = r.get("priority")?;
    let ms: Option<String> = r.get("milestone_id")?;
    Ok(Epic {
        id: EpicId(r.get("id")?),
        project_id: ProjectId(r.get("project_id")?),
        num: num as u32,
        milestone_id: ms.map(MilestoneId),
        title: r.get("title")?,
        outcome: r.get("outcome")?,
        description: r.get("description")?,
        status: parse_enum(&status_s)?,
        priority: prio as u8,
        sort_order: r.get("sort_order")?,
        version: r.get("version")?,
        created_at_ms: r.get("created_at_ms")?,
        updated_at_ms: r.get("updated_at_ms")?,
        closed_at_ms: r.get("closed_at_ms")?,
    })
}

pub fn row_to_task(r: &Row<'_>) -> rusqlite::Result<Task> {
    let status_s: String = r.get("status")?;
    let size_s: String = r.get("size")?;
    let tags_s: String = r.get("area_tags_json")?;
    let task_num: i64 = r.get("task_num")?;
    let sub_num: Option<i64> = r.get("sub_num")?;
    let prio: i64 = r.get("priority")?;
    let pct: i64 = r.get("pct")?;
    let drift: i64 = r.get("pace_drift_level")?;
    let no_commit: i64 = r.get("no_commit")?;
    let review_cycle: i64 = r.get("review_cycle")?;
    let retry_count: i64 = r.get("harness_retry_count")?;
    Ok(Task {
        id: TaskId(r.get("id")?),
        project_id: ProjectId(r.get("project_id")?),
        epic_id: r.get::<_, Option<String>>("epic_id")?.map(EpicId),
        milestone_id: r.get::<_, Option<String>>("milestone_id")?.map(MilestoneId),
        parent_task_id: r.get::<_, Option<String>>("parent_task_id")?.map(TaskId),
        task_num: task_num as u32,
        sub_num: sub_num.map(|n| n as u32),
        code: r.get("code")?,
        title: r.get("title")?,
        description: r.get("description")?,
        status: parse_enum(&status_s)?,
        priority: prio as u8,
        size: parse_enum(&size_s)?,
        area_tags: parse_json_vec(&tags_s)?,
        pct: pct as u8,
        status_msg: r.get("status_msg")?,
        stall_reason: r.get("stall_reason")?,
        stall_question_id: r
            .get::<_, Option<String>>("stall_question_id")?
            .map(QuestionId),
        assignee_principal_id: r
            .get::<_, Option<String>>("assignee_principal_id")?
            .map(PrincipalId),
        created_by_principal_id: r
            .get::<_, Option<String>>("created_by_principal_id")?
            .map(PrincipalId),
        active_ms_accum: r.get("active_ms_accum")?,
        blocked_ms_accum: r.get("blocked_ms_accum")?,
        pace_drift_level: drift as u8,
        branch: r.get("branch")?,
        commit_sha: r.get("commit_sha")?,
        pr_url: r.get("pr_url")?,
        no_commit: no_commit != 0,
        review_cycle: review_cycle as u32,
        harness_retry_count: retry_count as u32,
        completed_at_ms: r.get("completed_at_ms")?,
        deleted_at_ms: r.get("deleted_at_ms")?,
        version: r.get("version")?,
        created_at_ms: r.get("created_at_ms")?,
        updated_at_ms: r.get("updated_at_ms")?,
    })
}

pub fn row_to_lease(r: &Row<'_>) -> rusqlite::Result<TaskLease> {
    Ok(TaskLease {
        task_id: TaskId(r.get("task_id")?),
        project_id: ProjectId(r.get("project_id")?),
        holder_principal_id: PrincipalId(r.get("holder_principal_id")?),
        credential_id: r.get("credential_id")?,
        lease_token: r.get("lease_token")?,
        branch: r.get("branch")?,
        worktree_path: r.get("worktree_path")?,
        acquired_at_ms: r.get("acquired_at_ms")?,
        renewed_at_ms: r.get("renewed_at_ms")?,
        expires_at_ms: r.get("expires_at_ms")?,
        version: r.get("version")?,
    })
}

pub fn row_to_dep(r: &Row<'_>) -> rusqlite::Result<TaskDependency> {
    Ok(TaskDependency {
        project_id: ProjectId(r.get("project_id")?),
        task_id: TaskId(r.get("task_id")?),
        depends_on_task_id: TaskId(r.get("depends_on_task_id")?),
        created_at_ms: r.get("created_at_ms")?,
    })
}

pub fn row_to_span(r: &Row<'_>) -> rusqlite::Result<TaskStateSpan> {
    let status_s: String = r.get("status")?;
    Ok(TaskStateSpan {
        id: r.get("id")?,
        project_id: ProjectId(r.get("project_id")?),
        task_id: TaskId(r.get("task_id")?),
        status: parse_enum(&status_s)?,
        stall_kind: r.get("stall_kind")?,
        stall_question_id: r
            .get::<_, Option<String>>("stall_question_id")?
            .map(QuestionId),
        actor_principal_id: r
            .get::<_, Option<String>>("actor_principal_id")?
            .map(PrincipalId),
        started_at_ms: r.get("started_at_ms")?,
        ended_at_ms: r.get("ended_at_ms")?,
    })
}

pub fn row_to_scope_ledger(r: &Row<'_>) -> rusqlite::Result<ScopeLedgerEntry> {
    let reason_s: String = r.get("reason")?;
    Ok(ScopeLedgerEntry {
        id: r.get("id")?,
        project_id: ProjectId(r.get("project_id")?),
        milestone_id: r.get::<_, Option<String>>("milestone_id")?.map(MilestoneId),
        epic_id: r.get::<_, Option<String>>("epic_id")?.map(EpicId),
        task_id: TaskId(r.get("task_id")?),
        delta_total_weight: r.get("delta_total_weight")?,
        delta_done_weight: r.get("delta_done_weight")?,
        reason: parse_enum(&reason_s)?,
        event_seq: r.get("event_seq")?,
        created_at_ms: r.get("created_at_ms")?,
    })
}

pub fn row_to_capsule(r: &Row<'_>) -> rusqlite::Result<ContextCapsule> {
    let ek: String = r.get("entity_kind")?;
    let ts: String = r.get("test_status")?;
    Ok(ContextCapsule {
        id: CapsuleId(r.get("id")?),
        project_id: ProjectId(r.get("project_id")?),
        entity_kind: parse_enum(&ek)?,
        entity_id: r.get("entity_id")?,
        goal: r.get("goal")?,
        acceptance_criteria: r.get("acceptance_criteria")?,
        plan_md: r.get("plan_md")?,
        linked_decisions: parse_json_vec(&r.get::<_, String>("linked_decisions_json")?)?,
        linked_questions: parse_json_vec(&r.get::<_, String>("linked_questions_json")?)?,
        branch: r.get("branch")?,
        commit_sha: r.get("commit_sha")?,
        pr_url: r.get("pr_url")?,
        files_touched: parse_json_vec(&r.get::<_, String>("files_touched_json")?)?,
        test_status: parse_enum(&ts)?,
        test_summary: r.get("test_summary")?,
        remaining_steps: parse_json_vec(&r.get::<_, String>("remaining_steps_json")?)?,
        pitfalls: parse_json_vec(&r.get::<_, String>("pitfalls_json")?)?,
        checkpoint_note: r.get("checkpoint_note")?,
        checkpointed_by: r
            .get::<_, Option<String>>("checkpointed_by")?
            .map(PrincipalId),
        checkpointed_at_ms: r.get("checkpointed_at_ms")?,
        version: r.get("version")?,
        created_at_ms: r.get("created_at_ms")?,
        updated_at_ms: r.get("updated_at_ms")?,
    })
}

pub fn row_to_question(r: &Row<'_>) -> rusqlite::Result<Question> {
    let st: String = r.get("state")?;
    let num: i64 = r.get("num")?;
    let prio: i64 = r.get("priority")?;
    let sure: Option<i64> = r.get("current_pick_sure")?;
    Ok(Question {
        id: QuestionId(r.get("id")?),
        project_id: ProjectId(r.get("project_id")?),
        num: num as u32,
        task_id: r.get::<_, Option<String>>("task_id")?.map(TaskId),
        epic_id: r.get::<_, Option<String>>("epic_id")?.map(EpicId),
        title: r.get("title")?,
        why: r.get("why")?,
        body: r.get("body")?,
        options: parse_json_vec(&r.get::<_, String>("options_json")?)?,
        state: parse_enum(&st)?,
        priority: prio as u8,
        // D47: derived from priority, so legacy rows with a stale column stay consistent.
        blocking: is_blocking_question_priority(prio as u8),
        current_pick: r.get("current_pick")?,
        current_pick_sure: sure.map(|n| n as u8),
        current_pick_by: r
            .get::<_, Option<String>>("current_pick_by")?
            .map(PrincipalId),
        answer_summary: r.get("answer_summary")?,
        answered_by: r.get::<_, Option<String>>("answered_by")?.map(PrincipalId),
        retire_reason: r.get("retire_reason")?,
        asked_by: r.get::<_, Option<String>>("asked_by")?.map(PrincipalId),
        version: r.get("version")?,
        created_at_ms: r.get("created_at_ms")?,
        updated_at_ms: r.get("updated_at_ms")?,
        resolved_at_ms: r.get("resolved_at_ms")?,
    })
}

pub fn row_to_pick_history(r: &Row<'_>) -> rusqlite::Result<PickHistoryEntry> {
    let sure: i64 = r.get("sure_pct")?;
    Ok(PickHistoryEntry {
        id: r.get("id")?,
        project_id: ProjectId(r.get("project_id")?),
        question_id: QuestionId(r.get("question_id")?),
        principal_id: r.get::<_, Option<String>>("principal_id")?.map(PrincipalId),
        pick_text: r.get("pick_text")?,
        sure_pct: sure as u8,
        rationale: r.get("rationale")?,
        created_at_ms: r.get("created_at_ms")?,
    })
}

pub fn row_to_decision(r: &Row<'_>) -> rusqlite::Result<Decision> {
    let st: String = r.get("status")?;
    let num: i64 = r.get("num")?;
    Ok(Decision {
        id: DecisionId(r.get("id")?),
        project_id: ProjectId(r.get("project_id")?),
        num: num as u32,
        question_id: r.get::<_, Option<String>>("question_id")?.map(QuestionId),
        task_id: r.get::<_, Option<String>>("task_id")?.map(TaskId),
        epic_id: r.get::<_, Option<String>>("epic_id")?.map(EpicId),
        title: r.get("title")?,
        body: r.get("body")?,
        alternatives: parse_json_vec(&r.get::<_, String>("alternatives_json")?)?,
        status: parse_enum(&st)?,
        superseded_by_decision_id: r
            .get::<_, Option<String>>("superseded_by_decision_id")?
            .map(DecisionId),
        decided_by: r.get::<_, Option<String>>("decided_by")?.map(PrincipalId),
        version: r.get("version")?,
        created_at_ms: r.get("created_at_ms")?,
        updated_at_ms: r.get("updated_at_ms")?,
    })
}

pub fn row_to_approval(r: &Row<'_>) -> rusqlite::Result<Approval> {
    let ek: String = r.get("entity_kind")?;
    let v: String = r.get("verdict")?;
    Ok(Approval {
        id: ApprovalId(r.get("id")?),
        project_id: ProjectId(r.get("project_id")?),
        entity_kind: parse_enum(&ek)?,
        entity_id: r.get("entity_id")?,
        principal_id: PrincipalId(r.get("principal_id")?),
        verdict: parse_enum(&v)?,
        note: r.get("note")?,
        commit_sha: r.get("commit_sha")?,
        created_at_ms: r.get("created_at_ms")?,
        updated_at_ms: r.get("updated_at_ms")?,
    })
}

pub fn row_to_room(r: &Row<'_>) -> rusqlite::Result<Room> {
    let cw: i64 = r.get("coordinator_watch")?;
    let arch: i64 = r.get("archived")?;
    Ok(Room {
        id: RoomId(r.get("id")?),
        project_id: ProjectId(r.get("project_id")?),
        slug: r.get("slug")?,
        name: r.get("name")?,
        description: r.get("description")?,
        coordinator_watch: cw != 0,
        archived: arch != 0,
        created_at_ms: r.get("created_at_ms")?,
        updated_at_ms: r.get("updated_at_ms")?,
    })
}

pub fn row_to_thread(r: &Row<'_>) -> rusqlite::Result<Thread> {
    let sk: String = r.get("scope_kind")?;
    let st: String = r.get("status")?;
    let ek: Option<String> = r.get("entity_kind")?;
    let pk: Option<String> = r.get("promoted_entity_kind")?;
    Ok(Thread {
        id: ThreadId(r.get("id")?),
        project_id: ProjectId(r.get("project_id")?),
        scope_kind: parse_enum(&sk)?,
        room_id: r.get::<_, Option<String>>("room_id")?.map(RoomId),
        entity_kind: match ek {
            Some(s) => Some(parse_enum(&s)?),
            None => None,
        },
        entity_id: r.get("entity_id")?,
        title: r.get("title")?,
        root_message_id: r
            .get::<_, Option<String>>("root_message_id")?
            .map(MessageId),
        promoted_entity_kind: match pk {
            Some(s) => Some(parse_enum(&s)?),
            None => None,
        },
        promoted_entity_id: r.get("promoted_entity_id")?,
        status: parse_enum(&st)?,
        next_msg_seq: r.get("next_msg_seq")?,
        created_by: r.get::<_, Option<String>>("created_by")?.map(PrincipalId),
        created_at_ms: r.get("created_at_ms")?,
        updated_at_ms: r.get("updated_at_ms")?,
        last_message_at_ms: r.get("last_message_at_ms")?,
    })
}

pub fn row_to_subscription(r: &Row<'_>) -> rusqlite::Result<ThreadSubscription> {
    let st: String = r.get("state")?;
    Ok(ThreadSubscription {
        thread_id: ThreadId(r.get("thread_id")?),
        principal_id: PrincipalId(r.get("principal_id")?),
        state: parse_enum(&st)?,
        reason: r.get("reason")?,
        last_read_message_id: r
            .get::<_, Option<String>>("last_read_message_id")?
            .map(MessageId),
        last_read_seq: r.get("last_read_seq")?,
        created_at_ms: r.get("created_at_ms")?,
        updated_at_ms: r.get("updated_at_ms")?,
    })
}

pub fn row_to_message(r: &Row<'_>) -> rusqlite::Result<Message> {
    let pk: Option<String> = r.get("promoted_to_kind")?;
    Ok(Message {
        id: MessageId(r.get("id")?),
        project_id: ProjectId(r.get("project_id")?),
        thread_id: ThreadId(r.get("thread_id")?),
        seq_in_thread: r.get("seq_in_thread")?,
        author_principal_id: r
            .get::<_, Option<String>>("author_principal_id")?
            .map(PrincipalId),
        on_behalf_of_principal_id: r
            .get::<_, Option<String>>("on_behalf_of_principal_id")?
            .map(PrincipalId),
        body: r.get("body")?,
        mentions: parse_json_vec(&r.get::<_, String>("mentions_json")?)?,
        reply_to_message_id: r
            .get::<_, Option<String>>("reply_to_message_id")?
            .map(MessageId),
        promoted_to_kind: match pk {
            Some(s) => Some(parse_enum(&s)?),
            None => None,
        },
        promoted_to_id: r.get("promoted_to_id")?,
        edited_at_ms: r.get("edited_at_ms")?,
        deleted_at_ms: r.get("deleted_at_ms")?,
        created_at_ms: r.get("created_at_ms")?,
    })
}

pub fn row_to_event(r: &Row<'_>) -> rusqlite::Result<EventEnvelope> {
    let payload_str: String = r.get("payload_json")?;
    let payload: Value = serde_json::from_str(&payload_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(EventEnvelope {
        id: EventId(r.get("id")?),
        project_id: ProjectId(r.get("project_id")?),
        seq: r.get("seq")?,
        kind: r.get("kind")?,
        entity_kind: r.get("entity_kind")?,
        entity_id: r.get("entity_id")?,
        actor_principal_id: PrincipalId(r.get("actor_principal_id")?),
        owner_principal_id: r
            .get::<_, Option<String>>("owner_principal_id")?
            .map(PrincipalId),
        credential_id: r.get("credential_id")?,
        origin_connector_id: r.get("origin_connector_id")?,
        payload,
        created_at_ms: r.get("created_at_ms")?,
    })
}
