//! `CapsuleStore`, `CollabStore`, and `EventStore` implementations on SQLite WAL.

use crate::SqliteStorage;
use crate::event_hub::SqliteEventStream;
use crate::helpers::{
    append_event, row_to_approval, row_to_capsule, row_to_decision, row_to_event, row_to_message,
    row_to_pick_history, row_to_question, row_to_room, row_to_subscription, row_to_thread,
    to_json_str,
};
use crate::pool::map_sql_err;
use estado_core::clock;
use estado_core::domain::{
    ActorContext, Approval, CapsuleEntityKind, ContextCapsule, Decision, EntityKind, EventEnvelope,
    Message, PickHistoryEntry, Question, QuestionState, Room, SubscriptionState, TaskSize, Thread,
    ThreadSubscription, is_blocking_question_priority,
};
use estado_core::error::{StorageError, StorageResult};
use estado_core::ids::{
    ApprovalId, CapsuleId, DecisionId, MessageId, PrincipalId, ProjectId, QuestionId, RoomId,
    ThreadId,
};
use estado_core::storage::{
    ArtifactStore, AskQuestionInput, CapsuleStore, CheckpointInput, CollabStore,
    CreateArtifactInput, CreateDecisionInput, CreateEpicInput, CreateRoomInput, CreateTaskInput,
    EventStore, EventStream, PostMessageInput, PromoteMessageResult, RecordApprovalInput,
    UpsertCapsuleInput, WorkStore,
};
use rusqlite::{OptionalExtension, params};
use serde_json::json;
use std::sync::Arc;

fn resolve_entity_thread_title(
    conn: &rusqlite::Connection,
    entity_kind: EntityKind,
    entity_id: &str,
) -> String {
    let format_pair = |prefix: String, title: String| -> String {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            prefix
        } else {
            format!("{prefix}: {trimmed}")
        }
    };
    match entity_kind {
        EntityKind::Task => conn
            .query_row(
                "SELECT code, title FROM tasks WHERE id = ?1",
                [entity_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .ok()
            .map(|(code, title)| format_pair(format!("Task #{code}"), title))
            .unwrap_or_else(|| format!("Task {entity_id}")),
        EntityKind::Question => conn
            .query_row(
                "SELECT num, title FROM questions WHERE id = ?1",
                [entity_id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .ok()
            .map(|(num, title)| format_pair(format!("Q{num}"), title))
            .unwrap_or_else(|| format!("Question {entity_id}")),
        EntityKind::Epic => conn
            .query_row(
                "SELECT num, title FROM epics WHERE id = ?1",
                [entity_id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .ok()
            .map(|(num, title)| format_pair(format!("E{num}"), title))
            .unwrap_or_else(|| format!("Epic {entity_id}")),
        EntityKind::Decision => conn
            .query_row(
                "SELECT num, title FROM decisions WHERE id = ?1",
                [entity_id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .ok()
            .map(|(num, title)| format_pair(format!("D{num}"), title))
            .unwrap_or_else(|| format!("Decision {entity_id}")),
        EntityKind::Milestone => conn
            .query_row(
                "SELECT num, title FROM milestones WHERE id = ?1",
                [entity_id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .ok()
            .map(|(num, title)| format_pair(format!("MS{num}"), title))
            .unwrap_or_else(|| format!("Milestone {entity_id}")),
        EntityKind::Artifact => conn
            .query_row(
                "SELECT num, title FROM artifacts WHERE id = ?1",
                [entity_id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )
            .ok()
            .map(|(num, title)| format_pair(format!("A{num}"), title))
            .unwrap_or_else(|| format!("Artifact {entity_id}")),
    }
}

fn hydrate_thread_title(conn: &rusqlite::Connection, mut thread: Thread) -> Thread {
    if thread.title.trim().is_empty()
        && let (Some(kind), Some(eid)) = (thread.entity_kind, thread.entity_id.as_deref())
    {
        thread.title = resolve_entity_thread_title(conn, kind, eid);
    }
    thread
}

impl CapsuleStore for SqliteStorage {
    fn upsert_capsule(
        &self,
        actor: &ActorContext,
        input: UpsertCapsuleInput,
        expected_version: Option<i64>,
    ) -> StorageResult<ContextCapsule> {
        let now_ms = clock::now_ms();
        let (cap, seq) = self.inner.pool.write_tx(|tx| {
            let existing = tx
                .query_row(
                    "SELECT * FROM context_capsules WHERE entity_kind = ?1 AND entity_id = ?2",
                    params![input.entity_kind.as_str(), input.entity_id],
                    row_to_capsule,
                )
                .optional()
                .map_err(map_sql_err)?;

            if let Some(cur) = existing {
                if let Some(exp) = expected_version
                    && cur.version != exp
                {
                    return Err(StorageError::VersionConflict {
                        expected: exp,
                        actual: cur.version,
                    });
                }
                let goal = input.goal.unwrap_or(cur.goal);
                let ac = input.acceptance_criteria.unwrap_or(cur.acceptance_criteria);
                let plan = input.plan_md.unwrap_or(cur.plan_md);
                let decs = to_json_str(&input.linked_decisions.unwrap_or(cur.linked_decisions))?;
                let qs = to_json_str(&input.linked_questions.unwrap_or(cur.linked_questions))?;
                tx.execute(
                    "UPDATE context_capsules SET
                        goal = ?2, acceptance_criteria = ?3, plan_md = ?4,
                        linked_decisions_json = ?5, linked_questions_json = ?6,
                        version = version + 1, updated_at_ms = ?7
                     WHERE id = ?1",
                    params![cur.id.0, goal, ac, plan, decs, qs, now_ms],
                )
                .map_err(map_sql_err)?;
                let seq = append_event(
                    tx,
                    &cur.project_id,
                    actor,
                    "capsule.updated",
                    Some(input.entity_kind.as_str()),
                    Some(&input.entity_id),
                    &json!({ "goal": goal }),
                    now_ms,
                )?;
                let updated = tx
                    .query_row(
                        "SELECT * FROM context_capsules WHERE id = ?1",
                        [&cur.id.0],
                        row_to_capsule,
                    )
                    .map_err(map_sql_err)?;
                Ok((updated, seq))
            } else {
                let id = CapsuleId::new();
                let goal = input.goal.unwrap_or_default();
                let ac = input.acceptance_criteria.unwrap_or_default();
                let plan = input.plan_md.unwrap_or_default();
                let decs = to_json_str(&input.linked_decisions.unwrap_or_default())?;
                let qs = to_json_str(&input.linked_questions.unwrap_or_default())?;
                tx.execute(
                    "INSERT INTO context_capsules (
                        id, project_id, entity_kind, entity_id, goal, acceptance_criteria,
                        plan_md, linked_decisions_json, linked_questions_json,
                        created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
                    params![
                        id.0,
                        input.project_id.0,
                        input.entity_kind.as_str(),
                        input.entity_id,
                        goal,
                        ac,
                        plan,
                        decs,
                        qs,
                        now_ms,
                    ],
                )
                .map_err(map_sql_err)?;
                let seq = append_event(
                    tx,
                    &input.project_id,
                    actor,
                    "capsule.created",
                    Some(input.entity_kind.as_str()),
                    Some(&input.entity_id),
                    &json!({ "goal": goal }),
                    now_ms,
                )?;
                let created = tx
                    .query_row(
                        "SELECT * FROM context_capsules WHERE id = ?1",
                        [&id.0],
                        row_to_capsule,
                    )
                    .map_err(map_sql_err)?;
                Ok((created, seq))
            }
        })?;
        self.inner.hub.notify(&cap.project_id, seq);
        Ok(cap)
    }

    fn record_checkpoint(
        &self,
        actor: &ActorContext,
        input: CheckpointInput,
    ) -> StorageResult<ContextCapsule> {
        let now_ms = clock::now_ms();
        let (cap, seq) = self.inner.pool.write_tx(|tx| {
            let files_json = to_json_str(&input.files_touched)?;
            let rem_json = to_json_str(&input.remaining_steps)?;
            let pit_json = to_json_str(&input.pitfalls)?;

            let existing_id: Option<String> = tx
                .query_row(
                    "SELECT id FROM context_capsules WHERE entity_kind = ?1 AND entity_id = ?2",
                    params![input.entity_kind.as_str(), input.entity_id],
                    |r| r.get(0),
                )
                .optional()
                .map_err(map_sql_err)?;

            let cap_id = if let Some(cid) = existing_id {
                tx.execute(
                    "UPDATE context_capsules SET
                        branch = COALESCE(?2, branch),
                        commit_sha = COALESCE(?3, commit_sha),
                        pr_url = COALESCE(?4, pr_url),
                        files_touched_json = ?5,
                        test_status = ?6,
                        test_summary = ?7,
                        remaining_steps_json = ?8,
                        pitfalls_json = ?9,
                        checkpoint_note = ?10,
                        checkpointed_by = ?11,
                        checkpointed_at_ms = ?12,
                        version = version + 1,
                        updated_at_ms = ?12
                     WHERE id = ?1",
                    params![
                        cid,
                        input.branch.as_deref(),
                        input.commit_sha.as_deref(),
                        input.pr_url.as_deref(),
                        files_json,
                        input.test_status.as_str(),
                        input.test_summary.as_deref(),
                        rem_json,
                        pit_json,
                        input.note,
                        actor.actor_principal_id.0,
                        now_ms,
                    ],
                )
                .map_err(map_sql_err)?;
                cid
            } else {
                let cid = CapsuleId::new().0;
                tx.execute(
                    "INSERT INTO context_capsules (
                        id, project_id, entity_kind, entity_id,
                        branch, commit_sha, pr_url, files_touched_json,
                        test_status, test_summary, remaining_steps_json, pitfalls_json,
                        checkpoint_note, checkpointed_by, checkpointed_at_ms,
                        created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15, ?15)",
                    params![
                        cid,
                        input.project_id.0,
                        input.entity_kind.as_str(),
                        input.entity_id,
                        input.branch.as_deref(),
                        input.commit_sha.as_deref(),
                        input.pr_url.as_deref(),
                        files_json,
                        input.test_status.as_str(),
                        input.test_summary.as_deref(),
                        rem_json,
                        pit_json,
                        input.note,
                        actor.actor_principal_id.0,
                        now_ms,
                    ],
                )
                .map_err(map_sql_err)?;
                cid
            };

            // Keep Task git metadata synced with latest checkpoint
            if input.entity_kind == CapsuleEntityKind::Task {
                tx.execute(
                    "UPDATE tasks SET
                        branch = COALESCE(?2, branch),
                        commit_sha = COALESCE(?3, commit_sha),
                        pr_url = COALESCE(?4, pr_url),
                        updated_at_ms = ?5
                     WHERE id = ?1",
                    params![
                        input.entity_id,
                        input.branch.as_deref(),
                        input.commit_sha.as_deref(),
                        input.pr_url.as_deref(),
                        now_ms,
                    ],
                )
                .map_err(map_sql_err)?;
            }

            let seq = append_event(
                tx,
                &input.project_id,
                actor,
                "capsule.checkpointed",
                Some(input.entity_kind.as_str()),
                Some(&input.entity_id),
                &json!({
                    "branch": input.branch,
                    "commit_sha": input.commit_sha,
                    "pr_url": input.pr_url,
                    "test_status": input.test_status.as_str(),
                    "note": input.note,
                }),
                now_ms,
            )?;

            let updated = tx
                .query_row(
                    "SELECT * FROM context_capsules WHERE id = ?1",
                    [&cap_id],
                    row_to_capsule,
                )
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&cap.project_id, seq);
        Ok(cap)
    }

    fn get_capsule(
        &self,
        entity_kind: CapsuleEntityKind,
        entity_id: &str,
    ) -> StorageResult<Option<ContextCapsule>> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM context_capsules WHERE entity_kind = ?1 AND entity_id = ?2",
                params![entity_kind.as_str(), entity_id],
                row_to_capsule,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }
}

impl CollabStore for SqliteStorage {
    fn ask_question(
        &self,
        actor: &ActorContext,
        input: AskQuestionInput,
    ) -> StorageResult<Question> {
        if input.priority > 3 {
            return Err(StorageError::Validation("priority must be 0..=3".into()));
        }
        if let Some((_, sure)) = &input.pick
            && *sure > 100
        {
            return Err(StorageError::Validation(
                "pick sure_pct must be 0..=100".into(),
            ));
        }
        // D47: urgency comes from priority alone; the caller's `blocking` flag is ignored.
        let blocking = is_blocking_question_priority(input.priority);
        let now_ms = clock::now_ms();
        let (q, seq) = self.inner.pool.write_tx(|tx| {
            let num: i64 = tx
                .query_row(
                    "UPDATE projects SET next_question_num = next_question_num + 1 WHERE id = ?1 RETURNING next_question_num",
                    [&input.project_id.0],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)?;
            let id = QuestionId::new();
            let opts_json = to_json_str(&input.options)?;
            let (pick_text, pick_sure, pick_by) = match &input.pick {
                Some((t, s)) => (
                    Some(t.as_str()),
                    Some(*s as i64),
                    Some(actor.actor_principal_id.0.as_str()),
                ),
                None => (None, None, None),
            };
            tx.execute(
                "INSERT INTO questions (
                    id, project_id, num, task_id, epic_id, title, why, body, options_json,
                    state, priority, blocking, current_pick, current_pick_sure, current_pick_by,
                    asked_by, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'open', ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?16)",
                params![
                    id.0,
                    input.project_id.0,
                    num,
                    input.task_id.as_ref().map(|t| t.0.as_str()),
                    input.epic_id.as_ref().map(|e| e.0.as_str()),
                    input.title,
                    input.why,
                    input.body,
                    opts_json,
                    input.priority as i64,
                    if blocking { 1i64 } else { 0i64 },
                    pick_text,
                    pick_sure,
                    pick_by,
                    actor.actor_principal_id.0,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;

            if let Some((t, s)) = &input.pick {
                let ph_id = format!("pkh_{}", ulid::Ulid::new());
                tx.execute(
                    "INSERT INTO pick_history (id, project_id, question_id, principal_id, pick_text, sure_pct, rationale, created_at_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, NULL, ?7)",
                    params![
                        ph_id,
                        input.project_id.0,
                        id.0,
                        actor.actor_principal_id.0,
                        t,
                        *s as i64,
                        now_ms,
                    ],
                )
                .map_err(map_sql_err)?;
            }

            let seq = append_event(
                tx,
                &input.project_id,
                actor,
                "question.asked",
                Some("question"),
                Some(&id.0),
                &json!({ "num": num, "title": input.title, "priority": input.priority, "blocking": blocking }),
                now_ms,
            )?;

            let q = tx
                .query_row("SELECT * FROM questions WHERE id = ?1", [&id.0], row_to_question)
                .map_err(map_sql_err)?;
            Ok((q, seq))
        })?;
        self.inner.hub.notify(&q.project_id, seq);
        Ok(q)
    }

    fn propose_pick(
        &self,
        actor: &ActorContext,
        question_id: &QuestionId,
        pick_text: String,
        sure_pct: u8,
        rationale: Option<String>,
    ) -> StorageResult<Question> {
        if sure_pct > 100 {
            return Err(StorageError::Validation("sure_pct must be 0..=100".into()));
        }
        let now_ms = clock::now_ms();
        let (q, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row(
                    "SELECT * FROM questions WHERE id = ?1",
                    [&question_id.0],
                    row_to_question,
                )
                .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE questions SET
                    current_pick = ?2, current_pick_sure = ?3, current_pick_by = ?4,
                    version = version + 1, updated_at_ms = ?5
                 WHERE id = ?1",
                params![
                    question_id.0,
                    pick_text,
                    sure_pct as i64,
                    actor.actor_principal_id.0,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            let ph_id = format!("pkh_{}", ulid::Ulid::new());
            tx.execute(
                "INSERT INTO pick_history (id, project_id, question_id, principal_id, pick_text, sure_pct, rationale, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    ph_id,
                    cur.project_id.0,
                    question_id.0,
                    actor.actor_principal_id.0,
                    pick_text,
                    sure_pct as i64,
                    rationale.as_deref(),
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                "question.pick_updated",
                Some("question"),
                Some(&question_id.0),
                &json!({ "pick": pick_text, "sure_pct": sure_pct, "rationale": rationale }),
                now_ms,
            )?;
            let updated = tx
                .query_row(
                    "SELECT * FROM questions WHERE id = ?1",
                    [&question_id.0],
                    row_to_question,
                )
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&q.project_id, seq);
        Ok(q)
    }

    fn answer_question(
        &self,
        actor: &ActorContext,
        question_id: &QuestionId,
        summary: String,
    ) -> StorageResult<Question> {
        let now_ms = clock::now_ms();
        let (q, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row(
                    "SELECT * FROM questions WHERE id = ?1",
                    [&question_id.0],
                    row_to_question,
                )
                .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE questions SET
                    state = 'answered', answer_summary = ?2, answered_by = ?3,
                    resolved_at_ms = ?4, version = version + 1, updated_at_ms = ?4
                 WHERE id = ?1",
                params![question_id.0, summary, actor.actor_principal_id.0, now_ms],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                "question.answered",
                Some("question"),
                Some(&question_id.0),
                &json!({ "num": cur.num, "summary": summary }),
                now_ms,
            )?;
            let updated = tx
                .query_row(
                    "SELECT * FROM questions WHERE id = ?1",
                    [&question_id.0],
                    row_to_question,
                )
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&q.project_id, seq);
        Ok(q)
    }

    fn retire_question(
        &self,
        actor: &ActorContext,
        question_id: &QuestionId,
        reason: String,
    ) -> StorageResult<Question> {
        let now_ms = clock::now_ms();
        let (q, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row(
                    "SELECT * FROM questions WHERE id = ?1",
                    [&question_id.0],
                    row_to_question,
                )
                .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE questions SET
                    state = 'retired', retire_reason = ?2, resolved_at_ms = ?3,
                    version = version + 1, updated_at_ms = ?3
                 WHERE id = ?1",
                params![question_id.0, reason, now_ms],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                "question.retired",
                Some("question"),
                Some(&question_id.0),
                &json!({ "num": cur.num, "reason": reason }),
                now_ms,
            )?;
            let updated = tx
                .query_row(
                    "SELECT * FROM questions WHERE id = ?1",
                    [&question_id.0],
                    row_to_question,
                )
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&q.project_id, seq);
        Ok(q)
    }

    fn list_questions(
        &self,
        project_id: &ProjectId,
        state: Option<QuestionState>,
    ) -> StorageResult<Vec<Question>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM questions
                     WHERE project_id = ?1 AND (?2 IS NULL OR state = ?2)
                     ORDER BY priority ASC, num ASC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map(
                    params![project_id.0, state.map(|s| s.as_str())],
                    row_to_question,
                )
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn list_pick_history(&self, question_id: &QuestionId) -> StorageResult<Vec<PickHistoryEntry>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM pick_history WHERE question_id = ?1 ORDER BY created_at_ms ASC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map([&question_id.0], row_to_pick_history)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn create_decision(
        &self,
        actor: &ActorContext,
        input: CreateDecisionInput,
    ) -> StorageResult<Decision> {
        let now_ms = clock::now_ms();
        let (dec, seq) = self.inner.pool.write_tx(|tx| {
            let num: i64 = tx
                .query_row(
                    "UPDATE projects SET next_decision_num = next_decision_num + 1 WHERE id = ?1 RETURNING next_decision_num",
                    [&input.project_id.0],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)?;
            let id = DecisionId::new();
            let alts_json = to_json_str(&input.alternatives)?;
            tx.execute(
                "INSERT INTO decisions (
                    id, project_id, num, question_id, task_id, epic_id,
                    title, body, alternatives_json, status, decided_by,
                    created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?12)",
                params![
                    id.0,
                    input.project_id.0,
                    num,
                    input.question_id.as_ref().map(|q| q.0.as_str()),
                    input.task_id.as_ref().map(|t| t.0.as_str()),
                    input.epic_id.as_ref().map(|e| e.0.as_str()),
                    input.title,
                    input.body,
                    alts_json,
                    input.status.as_str(),
                    actor.actor_principal_id.0,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &input.project_id,
                actor,
                "decision.created",
                Some("decision"),
                Some(&id.0),
                &json!({ "num": num, "title": input.title, "status": input.status.as_str() }),
                now_ms,
            )?;
            let dec = tx
                .query_row("SELECT * FROM decisions WHERE id = ?1", [&id.0], row_to_decision)
                .map_err(map_sql_err)?;
            Ok((dec, seq))
        })?;
        self.inner.hub.notify(&dec.project_id, seq);
        Ok(dec)
    }

    fn update_decision(
        &self,
        actor: &ActorContext,
        decision_id: &DecisionId,
        input: CreateDecisionInput,
    ) -> StorageResult<Decision> {
        let now_ms = clock::now_ms();
        let (dec, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row(
                    "SELECT * FROM decisions WHERE id = ?1",
                    [&decision_id.0],
                    row_to_decision,
                )
                .map_err(map_sql_err)?;
            let alts_json = to_json_str(&input.alternatives)?;
            tx.execute(
                "UPDATE decisions
                 SET question_id = ?2, task_id = ?3, epic_id = ?4,
                     title = ?5, body = ?6, alternatives_json = ?7,
                     updated_at_ms = ?8
                 WHERE id = ?1",
                params![
                    decision_id.0,
                    input.question_id.as_ref().map(|q| q.0.as_str()),
                    input.task_id.as_ref().map(|t| t.0.as_str()),
                    input.epic_id.as_ref().map(|e| e.0.as_str()),
                    input.title,
                    input.body,
                    alts_json,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                "decision.updated",
                Some("decision"),
                Some(&decision_id.0),
                &json!({ "num": cur.num, "title": input.title }),
                now_ms,
            )?;
            let dec = tx
                .query_row(
                    "SELECT * FROM decisions WHERE id = ?1",
                    [&decision_id.0],
                    row_to_decision,
                )
                .map_err(map_sql_err)?;
            Ok((dec, seq))
        })?;
        self.inner.hub.notify(&dec.project_id, seq);
        Ok(dec)
    }

    fn supersede_decision(
        &self,
        actor: &ActorContext,
        old_id: &DecisionId,
        new_id: &DecisionId,
    ) -> StorageResult<Decision> {
        let now_ms = clock::now_ms();
        let (dec, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row(
                    "SELECT * FROM decisions WHERE id = ?1",
                    [&old_id.0],
                    row_to_decision,
                )
                .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE decisions SET status = 'superseded', superseded_by_decision_id = ?2,
                 version = version + 1, updated_at_ms = ?3 WHERE id = ?1",
                params![old_id.0, new_id.0, now_ms],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                "decision.superseded",
                Some("decision"),
                Some(&old_id.0),
                &json!({ "superseded_by": new_id.0 }),
                now_ms,
            )?;
            let updated = tx
                .query_row(
                    "SELECT * FROM decisions WHERE id = ?1",
                    [&old_id.0],
                    row_to_decision,
                )
                .map_err(map_sql_err)?;
            Ok((updated, seq))
        })?;
        self.inner.hub.notify(&dec.project_id, seq);
        Ok(dec)
    }

    fn list_decisions(&self, project_id: &ProjectId) -> StorageResult<Vec<Decision>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare("SELECT * FROM decisions WHERE project_id = ?1 ORDER BY num ASC")
                .map_err(map_sql_err)?;
            let out = st
                .query_map([&project_id.0], row_to_decision)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn record_approval(
        &self,
        actor: &ActorContext,
        input: RecordApprovalInput,
    ) -> StorageResult<Approval> {
        let now_ms = clock::now_ms();
        let (apr, seq) = self.inner.pool.write_tx(|tx| {
            let id = ApprovalId::new();
            tx.execute(
                "INSERT INTO approvals (
                    id, project_id, entity_kind, entity_id, principal_id,
                    verdict, note, commit_sha, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)
                 ON CONFLICT(entity_kind, entity_id, principal_id) DO UPDATE SET
                    verdict = excluded.verdict,
                    note = excluded.note,
                    commit_sha = excluded.commit_sha,
                    updated_at_ms = excluded.updated_at_ms",
                params![
                    id.0,
                    input.project_id.0,
                    input.entity_kind.as_str(),
                    input.entity_id,
                    actor.actor_principal_id.0,
                    input.verdict.as_str(),
                    input.note.as_deref(),
                    input.commit_sha.as_deref(),
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &input.project_id,
                actor,
                "approval.recorded",
                Some(input.entity_kind.as_str()),
                Some(&input.entity_id),
                &json!({ "verdict": input.verdict.as_str(), "note": input.note }),
                now_ms,
            )?;
            let apr = tx
                .query_row(
                    "SELECT * FROM approvals WHERE entity_kind = ?1 AND entity_id = ?2 AND principal_id = ?3",
                    params![
                        input.entity_kind.as_str(),
                        input.entity_id,
                        actor.actor_principal_id.0,
                    ],
                    row_to_approval,
                )
                .map_err(map_sql_err)?;
            Ok((apr, seq))
        })?;
        self.inner.hub.notify(&apr.project_id, seq);
        Ok(apr)
    }

    fn list_approvals(
        &self,
        project_id: &ProjectId,
        entity_kind: EntityKind,
        entity_id: &str,
    ) -> StorageResult<Vec<Approval>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM approvals
                     WHERE project_id = ?1 AND entity_kind = ?2 AND entity_id = ?3
                     ORDER BY updated_at_ms ASC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map(
                    params![project_id.0, entity_kind.as_str(), entity_id],
                    row_to_approval,
                )
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn create_room(&self, actor: &ActorContext, input: CreateRoomInput) -> StorageResult<Room> {
        let slug = estado_core::project::slugify(&input.slug);
        let now_ms = clock::now_ms();
        let (room, seq) = self.inner.pool.write_tx(|tx| {
            let id = RoomId::new();
            tx.execute(
                "INSERT INTO rooms (
                    id, project_id, slug, name, description, coordinator_watch,
                    archived, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, ?7, ?7)",
                params![
                    id.0,
                    input.project_id.0,
                    slug,
                    input.name,
                    input.description,
                    if input.coordinator_watch { 1i64 } else { 0i64 },
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &input.project_id,
                actor,
                "room.created",
                Some("room"),
                Some(&id.0),
                &json!({ "slug": slug, "name": input.name, "coordinator_watch": input.coordinator_watch }),
                now_ms,
            )?;
            let room = tx
                .query_row("SELECT * FROM rooms WHERE id = ?1", [&id.0], row_to_room)
                .map_err(map_sql_err)?;
            Ok((room, seq))
        })?;
        self.inner.hub.notify(&room.project_id, seq);
        Ok(room)
    }

    fn list_rooms(&self, project_id: &ProjectId) -> StorageResult<Vec<Room>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare("SELECT * FROM rooms WHERE project_id = ?1 AND archived = 0 ORDER BY created_at_ms ASC")
                .map_err(map_sql_err)?;
            let out = st
                .query_map([&project_id.0], row_to_room)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn archive_room(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        room_id: &RoomId,
    ) -> StorageResult<()> {
        let now_ms = clock::now_ms();
        let seq = self.inner.pool.write_tx(|tx| {
            let room = tx
                .query_row(
                    "SELECT * FROM rooms WHERE id = ?1 AND project_id = ?2 AND archived = 0",
                    params![room_id.0, project_id.0],
                    row_to_room,
                )
                .optional()
                .map_err(map_sql_err)?
                .ok_or_else(|| StorageError::NotFound(format!("room {}", room_id.0)))?;
            if room.slug == "general" {
                return Err(StorageError::Validation(
                    "cannot archive the default #general room".into(),
                ));
            }
            tx.execute(
                "UPDATE rooms SET archived = 1, updated_at_ms = ?2 WHERE id = ?1",
                params![room_id.0, now_ms],
            )
            .map_err(map_sql_err)?;
            // Ack unread inbox items for threads in this room so no ghost badges remain.
            tx.execute(
                "UPDATE inbox_items
                 SET read_at_ms = COALESCE(read_at_ms, ?2),
                     acked_at_ms = COALESCE(acked_at_ms, ?2)
                 WHERE project_id = ?1
                   AND thread_id IN (SELECT id FROM threads WHERE room_id = ?3)",
                params![project_id.0, now_ms, room_id.0],
            )
            .map_err(map_sql_err)?;
            append_event(
                tx,
                project_id,
                actor,
                "room.archived",
                Some("room"),
                Some(&room_id.0),
                &json!({ "slug": room.slug, "name": room.name }),
                now_ms,
            )
        })?;
        self.inner.hub.notify(project_id, seq);
        Ok(())
    }

    fn delete_thread(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        thread_id: &ThreadId,
    ) -> StorageResult<()> {
        let now_ms = clock::now_ms();
        let seq = self.inner.pool.write_tx(|tx| {
            let thread = tx
                .query_row(
                    "SELECT * FROM threads WHERE id = ?1 AND project_id = ?2",
                    params![thread_id.0, project_id.0],
                    row_to_thread,
                )
                .optional()
                .map_err(map_sql_err)?
                .ok_or_else(|| StorageError::NotFound(format!("thread {}", thread_id.0)))?;
            tx.execute(
                "DELETE FROM inbox_items WHERE project_id = ?1 AND thread_id = ?2",
                params![project_id.0, thread_id.0],
            )
            .map_err(map_sql_err)?;
            tx.execute("DELETE FROM threads WHERE id = ?1", [&thread_id.0])
                .map_err(map_sql_err)?;
            append_event(
                tx,
                project_id,
                actor,
                "thread.deleted",
                Some("thread"),
                Some(&thread_id.0),
                &json!({ "title": thread.title, "room_id": thread.room_id.map(|r| r.0) }),
                now_ms,
            )
        })?;
        self.inner.hub.notify(project_id, seq);
        Ok(())
    }

    fn ensure_entity_thread(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        entity_kind: EntityKind,
        entity_id: &str,
    ) -> StorageResult<Thread> {
        let now_ms = clock::now_ms();
        self.inner.pool.write_tx(|tx| {
            let resolved_title = resolve_entity_thread_title(tx, entity_kind, entity_id);
            if let Some(mut existing) = tx
                .query_row(
                    "SELECT * FROM threads WHERE project_id = ?1 AND scope_kind = 'entity' AND entity_kind = ?2 AND entity_id = ?3",
                    params![project_id.0, entity_kind.as_str(), entity_id],
                    row_to_thread,
                )
                .optional()
                .map_err(map_sql_err)?
            {
                if existing.title.trim().is_empty() && !resolved_title.is_empty() {
                    let _ = tx.execute(
                        "UPDATE threads SET title = ?2 WHERE id = ?1",
                        params![existing.id.0, resolved_title],
                    );
                    existing.title = resolved_title;
                }
                return Ok(existing);
            }
            let id = ThreadId::new();
            tx.execute(
                "INSERT INTO threads (
                    id, project_id, scope_kind, room_id, entity_kind, entity_id,
                    title, status, next_msg_seq, created_by, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, 'entity', NULL, ?3, ?4, ?5, 'open', 0, ?6, ?7, ?7)",
                params![
                    id.0,
                    project_id.0,
                    entity_kind.as_str(),
                    entity_id,
                    resolved_title,
                    actor.actor_principal_id.0,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            tx.query_row("SELECT * FROM threads WHERE id = ?1", [&id.0], row_to_thread)
                .map_err(map_sql_err)
        })
    }

    fn create_room_thread(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        room_id: &RoomId,
        title: String,
    ) -> StorageResult<Thread> {
        let now_ms = clock::now_ms();
        let (thread, seq) = self.inner.pool.write_tx(|tx| {
            let id = ThreadId::new();
            tx.execute(
                "INSERT INTO threads (
                    id, project_id, scope_kind, room_id, entity_kind, entity_id,
                    title, status, next_msg_seq, created_by, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, 'room', ?3, NULL, NULL, ?4, 'open', 0, ?5, ?6, ?6)",
                params![
                    id.0,
                    project_id.0,
                    room_id.0,
                    title,
                    actor.actor_principal_id.0,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            // Auto-subscribe thread creator
            tx.execute(
                "INSERT OR IGNORE INTO thread_subscriptions (
                    thread_id, principal_id, state, reason, last_read_seq, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, 'subscribed', 'authored', 0, ?3, ?3)",
                params![id.0, actor.actor_principal_id.0, now_ms],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                project_id,
                actor,
                "thread.created",
                Some("thread"),
                Some(&id.0),
                &json!({ "room_id": room_id.0, "title": title }),
                now_ms,
            )?;
            let thread = tx
                .query_row("SELECT * FROM threads WHERE id = ?1", [&id.0], row_to_thread)
                .map_err(map_sql_err)?;
            Ok((thread, seq))
        })?;
        self.inner.hub.notify(&thread.project_id, seq);
        Ok(thread)
    }

    fn list_threads(
        &self,
        project_id: &ProjectId,
        room_id: Option<&RoomId>,
    ) -> StorageResult<Vec<Thread>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM threads
                     WHERE project_id = ?1 AND (?2 IS NULL OR room_id = ?2)
                     ORDER BY COALESCE(last_message_at_ms, created_at_ms) DESC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map(
                    params![project_id.0, room_id.map(|r| r.0.as_str())],
                    row_to_thread,
                )
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?
                .into_iter()
                .map(|t| hydrate_thread_title(conn, t))
                .collect();
            Ok(out)
        })
    }

    fn post_message(
        &self,
        actor: &ActorContext,
        input: PostMessageInput,
    ) -> StorageResult<Message> {
        let now_ms = clock::now_ms();
        let (msg, seq) = self.inner.pool.write_tx(|tx| {
            let msg_seq: i64 = tx
                .query_row(
                    "UPDATE threads SET next_msg_seq = next_msg_seq + 1, last_message_at_ms = ?2, updated_at_ms = ?2
                     WHERE id = ?1 RETURNING next_msg_seq",
                    params![input.thread_id.0, now_ms],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)?;
            let id = MessageId::new();
            let mention_ids: Vec<String> = input.mentions.iter().map(|p| p.0.clone()).collect();
            let mentions_json = to_json_str(&mention_ids)?;

            tx.execute(
                "INSERT INTO messages (
                    id, project_id, thread_id, seq_in_thread,
                    author_principal_id, on_behalf_of_principal_id,
                    body, mentions_json, reply_to_message_id, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    id.0,
                    input.project_id.0,
                    input.thread_id.0,
                    msg_seq,
                    actor.actor_principal_id.0,
                    input.on_behalf_of_principal_id.as_ref().map(|p| p.0.as_str()),
                    input.body,
                    mentions_json,
                    input.reply_to_message_id.as_ref().map(|m| m.0.as_str()),
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;

            if msg_seq == 1 {
                tx.execute(
                    "UPDATE threads SET root_message_id = ?2 WHERE id = ?1 AND root_message_id IS NULL",
                    params![input.thread_id.0, id.0],
                )
                .map_err(map_sql_err)?;
            }

            // Auto-subscribe author (if not muted) and all @mentioned principals to this exact thread
            tx.execute(
                "INSERT OR IGNORE INTO thread_subscriptions (
                    thread_id, principal_id, state, reason, last_read_seq, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, 'subscribed', 'authored', ?3, ?4, ?4)",
                params![input.thread_id.0, actor.actor_principal_id.0, msg_seq, now_ms],
            )
            .map_err(map_sql_err)?;
            for m in &input.mentions {
                tx.execute(
                    "INSERT INTO thread_subscriptions (
                        thread_id, principal_id, state, reason, last_read_seq, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, 'subscribed', 'mentioned', 0, ?3, ?3)
                     ON CONFLICT(thread_id, principal_id) DO UPDATE SET
                        state = 'subscribed', reason = 'mentioned', updated_at_ms = excluded.updated_at_ms",
                    params![input.thread_id.0, m.0, now_ms],
                )
                .map_err(map_sql_err)?;
            }

            let seq = append_event(
                tx,
                &input.project_id,
                actor,
                "message.posted",
                Some("thread"),
                Some(&input.thread_id.0),
                &json!({ "message_id": id.0, "seq_in_thread": msg_seq, "mentions": mention_ids }),
                now_ms,
            )?;

            let msg = tx
                .query_row("SELECT * FROM messages WHERE id = ?1", [&id.0], row_to_message)
                .map_err(map_sql_err)?;
            Ok((msg, seq))
        })?;
        self.inner.hub.notify(&msg.project_id, seq);
        Ok(msg)
    }

    fn list_messages(&self, thread_id: &ThreadId) -> StorageResult<Vec<Message>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare("SELECT * FROM messages WHERE thread_id = ?1 AND deleted_at_ms IS NULL ORDER BY seq_in_thread ASC")
                .map_err(map_sql_err)?;
            let out = st
                .query_map([&thread_id.0], row_to_message)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn set_thread_subscription(
        &self,
        thread_id: &ThreadId,
        principal_id: &PrincipalId,
        state: SubscriptionState,
        reason: String,
    ) -> StorageResult<ThreadSubscription> {
        let now_ms = clock::now_ms();
        self.inner.pool.write_tx(|tx| {
            tx.execute(
                "INSERT INTO thread_subscriptions (
                    thread_id, principal_id, state, reason, last_read_seq, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, 0, ?5, ?5)
                 ON CONFLICT(thread_id, principal_id) DO UPDATE SET
                    state = excluded.state, reason = excluded.reason, updated_at_ms = excluded.updated_at_ms",
                params![thread_id.0, principal_id.0, state.as_str(), reason, now_ms],
            )
            .map_err(map_sql_err)?;
            tx.query_row(
                "SELECT * FROM thread_subscriptions WHERE thread_id = ?1 AND principal_id = ?2",
                params![thread_id.0, principal_id.0],
                row_to_subscription,
            )
            .map_err(map_sql_err)
        })
    }

    fn list_thread_subscriptions(
        &self,
        thread_id: &ThreadId,
    ) -> StorageResult<Vec<ThreadSubscription>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare("SELECT * FROM thread_subscriptions WHERE thread_id = ?1 ORDER BY created_at_ms ASC")
                .map_err(map_sql_err)?;
            let out = st
                .query_map([&thread_id.0], row_to_subscription)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn mark_thread_read(
        &self,
        thread_id: &ThreadId,
        principal_id: &PrincipalId,
        last_read_seq: i64,
    ) -> StorageResult<()> {
        let now_ms = clock::now_ms();
        self.inner.pool.write_tx(|tx| {
            tx.execute(
                "UPDATE thread_subscriptions SET last_read_seq = MAX(last_read_seq, ?3), updated_at_ms = ?4
                 WHERE thread_id = ?1 AND principal_id = ?2",
                params![thread_id.0, principal_id.0, last_read_seq, now_ms],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    fn promote_message_to_entity(
        &self,
        actor: &ActorContext,
        message_id: &MessageId,
        target_kind: EntityKind,
        title: String,
    ) -> StorageResult<PromoteMessageResult> {
        let msg = self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM messages WHERE id = ?1",
                [&message_id.0],
                row_to_message,
            )
            .map_err(map_sql_err)
        })?;

        let entity_id = match target_kind {
            EntityKind::Task => {
                self.create_task(
                    actor,
                    CreateTaskInput {
                        project_id: msg.project_id.clone(),
                        epic_id: None,
                        milestone_id: None,
                        title,
                        description: msg.body.clone(),
                        priority: 2,
                        size: TaskSize::M,
                        area_tags: vec![],
                        assignee_principal_id: None,
                    },
                )?
                .id
                .0
            }
            EntityKind::Epic => {
                self.create_epic(
                    actor,
                    CreateEpicInput {
                        project_id: msg.project_id.clone(),
                        milestone_id: None,
                        title,
                        outcome: msg.body.clone(),
                        description: String::new(),
                        priority: 2,
                    },
                )?
                .id
                .0
            }
            EntityKind::Question => {
                self.ask_question(
                    actor,
                    AskQuestionInput {
                        project_id: msg.project_id.clone(),
                        task_id: None,
                        epic_id: None,
                        title,
                        why: String::new(),
                        body: msg.body.clone(),
                        options: vec![],
                        priority: 2,
                        blocking: false,
                        pick: None,
                    },
                )?
                .id
                .0
            }
            EntityKind::Decision => {
                self.create_decision(
                    actor,
                    CreateDecisionInput {
                        project_id: msg.project_id.clone(),
                        question_id: None,
                        task_id: None,
                        epic_id: None,
                        title,
                        body: msg.body.clone(),
                        alternatives: vec![],
                        status: estado_core::domain::DecisionStatus::Accepted,
                    },
                )?
                .id
                .0
            }
            EntityKind::Milestone => {
                return Err(StorageError::Validation(
                    "promoting a message directly to Milestone is not supported".into(),
                ));
            }
            EntityKind::Artifact => {
                self.create_artifact(
                    actor,
                    CreateArtifactInput {
                        project_id: msg.project_id.clone(),
                        kind: estado_core::domain::ArtifactKind::Report,
                        status: estado_core::domain::ArtifactStatus::Draft,
                        title,
                        summary: String::new(),
                        content_md: msg.body.clone(),
                        mime_type: "text/markdown".into(),
                        repo_path: None,
                        external_url: None,
                        entity_kind: None,
                        entity_id: None,
                        commit_sha: None,
                        supersedes_artifact_id: None,
                    },
                )?
                .id
                .0
            }
        };

        let now_ms = clock::now_ms();
        let (updated_msg, seq) = self.inner.pool.write_tx(|tx| {
            tx.execute(
                "UPDATE messages SET promoted_to_kind = ?2, promoted_to_id = ?3 WHERE id = ?1",
                params![message_id.0, target_kind.as_str(), entity_id],
            )
            .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE threads SET promoted_entity_kind = ?2, promoted_entity_id = ?3, updated_at_ms = ?4 WHERE id = ?1",
                params![msg.thread_id.0, target_kind.as_str(), entity_id, now_ms],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &msg.project_id,
                actor,
                "message.promoted",
                Some(target_kind.as_str()),
                Some(&entity_id),
                &json!({ "message_id": message_id.0, "target_kind": target_kind.as_str(), "entity_id": entity_id }),
                now_ms,
            )?;
            let m = tx
                .query_row("SELECT * FROM messages WHERE id = ?1", [&message_id.0], row_to_message)
                .map_err(map_sql_err)?;
            Ok((m, seq))
        })?;
        self.inner.hub.notify(&msg.project_id, seq);

        Ok(PromoteMessageResult {
            message: updated_msg,
            entity_kind: target_kind,
            entity_id,
        })
    }

    fn get_question(&self, question_id: &QuestionId) -> StorageResult<Question> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM questions WHERE id = ?1",
                [&question_id.0],
                row_to_question,
            )
            .map_err(map_sql_err)
        })
    }

    fn get_thread(&self, thread_id: &ThreadId) -> StorageResult<Thread> {
        self.inner.pool.read(|conn| {
            let th = conn
                .query_row(
                    "SELECT * FROM threads WHERE id = ?1",
                    [&thread_id.0],
                    row_to_thread,
                )
                .map_err(map_sql_err)?;
            Ok(hydrate_thread_title(conn, th))
        })
    }

    fn list_principal_subscriptions(
        &self,
        principal_id: &PrincipalId,
        project_id: &ProjectId,
    ) -> StorageResult<Vec<ThreadSubscription>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT s.* FROM thread_subscriptions s
                     JOIN threads t ON t.id = s.thread_id
                     WHERE s.principal_id = ?1 AND t.project_id = ?2
                     ORDER BY s.updated_at_ms DESC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map(params![principal_id.0, project_id.0], row_to_subscription)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }
}

impl EventStore for SqliteStorage {
    fn list_events(
        &self,
        project_id: &ProjectId,
        since_seq: i64,
        limit: usize,
    ) -> StorageResult<Vec<EventEnvelope>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM events
                     WHERE project_id = ?1 AND seq > ?2
                     ORDER BY seq ASC
                     LIMIT ?3",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map(params![project_id.0, since_seq, limit as i64], row_to_event)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn list_events_desc(
        &self,
        project_id: &ProjectId,
        since_seq: i64,
        limit: usize,
    ) -> StorageResult<Vec<EventEnvelope>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM events
                     WHERE project_id = ?1 AND seq > ?2
                     ORDER BY seq DESC
                     LIMIT ?3",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map(params![project_id.0, since_seq, limit as i64], row_to_event)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn latest_seq(&self, project_id: &ProjectId) -> StorageResult<i64> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT next_seq FROM projects WHERE id = ?1",
                [&project_id.0],
                |r| r.get(0),
            )
            .map_err(map_sql_err)
        })
    }

    fn subscribe(&self, project_id: &ProjectId, since_seq: i64) -> StorageResult<EventStream> {
        // Register live channel BEFORE querying DB (backfill-then-tail invariant).
        let rx = self.inner.hub.subscribe(project_id);
        let store = Arc::new(self.clone());
        Ok(EventStream::new(SqliteEventStream::new(
            store,
            project_id.clone(),
            since_seq,
            rx,
        )))
    }
}
