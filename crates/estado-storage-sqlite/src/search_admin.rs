//! `SearchStore` (FTS5) and `AdminStore` (`VACUUM INTO` backup + snapshot JSONL/Markdown export/import).

use crate::SqliteStorage;
use crate::helpers::{
    parse_enum, row_to_approval, row_to_capsule, row_to_decision, row_to_dep, row_to_epic,
    row_to_event, row_to_message, row_to_milestone, row_to_pick_history, row_to_principal,
    row_to_project, row_to_question, row_to_room, row_to_scope_ledger, row_to_span,
    row_to_subscription, row_to_task, row_to_thread, to_json_str,
};
use crate::pool::map_sql_err;
use estado_core::clock;
use estado_core::domain::{ActorContext, Project, SearchEntityKind, SearchHit};
use estado_core::error::{StorageError, StorageResult};
use estado_core::ids::ProjectId;
use estado_core::storage::{AdminStore, BackupReport, ProjectSnapshot, SearchStore};
use rusqlite::{Connection, params};
use std::collections::HashMap;
use std::path::Path;

/// Convert free-text user input into safe FTS5 quoted tokens (`"tok1" "tok2"`).
pub fn sanitize_fts_query(raw: &str) -> Option<String> {
    let tokens: Vec<String> = raw
        .split_whitespace()
        .filter_map(|t| {
            let cleaned: String = t
                .chars()
                .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '-')
                .collect();
            if cleaned.is_empty() {
                None
            } else {
                Some(format!("\"{cleaned}\""))
            }
        })
        .collect();
    if tokens.is_empty() {
        None
    } else {
        Some(tokens.join(" "))
    }
}

impl SearchStore for SqliteStorage {
    fn search(
        &self,
        project_id: &ProjectId,
        query: &str,
        kind_filter: Option<SearchEntityKind>,
        limit: usize,
        offset: usize,
    ) -> StorageResult<Vec<SearchHit>> {
        let Some(fts_query) = sanitize_fts_query(query) else {
            return Ok(Vec::new());
        };
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT d.entity_kind, d.entity_id, d.code, d.title,
                            snippet(fts_index, 1, '[', ']', '…', 20) AS snippet,
                            bm25(fts_index, 5.0, 1.0) AS rank
                     FROM fts_index
                     JOIN search_documents d ON d.rowid = fts_index.rowid
                     WHERE fts_index MATCH ?1
                       AND d.project_id = ?2
                       AND (?3 IS NULL OR d.entity_kind = ?3)
                     ORDER BY rank ASC
                     LIMIT ?4 OFFSET ?5",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map(
                    params![
                        fts_query,
                        project_id.0,
                        kind_filter.map(|k| k.as_str()),
                        limit as i64,
                        offset as i64,
                    ],
                    |r| {
                        let kind_s: String = r.get(0)?;
                        Ok(SearchHit {
                            entity_kind: parse_enum(&kind_s)?,
                            entity_id: r.get(1)?,
                            code: r.get(2)?,
                            title: r.get(3)?,
                            snippet: r.get(4)?,
                            rank: r.get(5)?,
                        })
                    },
                )
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn rebuild_search_index(&self) -> StorageResult<()> {
        self.inner.pool.write_tx(|tx| {
            tx.execute("INSERT INTO fts_index(fts_index) VALUES('rebuild')", [])
                .map_err(map_sql_err)?;
            Ok(())
        })
    }
}

impl AdminStore for SqliteStorage {
    fn db_path(&self) -> Option<&Path> {
        Some(self.inner.pool.path())
    }

    fn backup_to(&self, dest_path: &Path) -> StorageResult<BackupReport> {
        if let Some(parent) = dest_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| StorageError::Backend(format!("create backup dir: {e}")))?;
        }
        if dest_path.exists() {
            std::fs::remove_file(dest_path)
                .map_err(|e| StorageError::Backend(format!("remove existing backup file: {e}")))?;
        }
        let dest_str = dest_path
            .to_str()
            .ok_or_else(|| StorageError::Validation("backup path must be valid UTF-8".into()))?;
        self.inner.pool.with_writer(|conn| {
            conn.execute("VACUUM INTO ?1", [dest_str])
                .map_err(map_sql_err)?;
            Ok(())
        })?;

        // Verify the snapshot with PRAGMA quick_check
        let check_conn = Connection::open(dest_path).map_err(map_sql_err)?;
        let res: String = check_conn
            .query_row("PRAGMA quick_check", [], |r| r.get(0))
            .map_err(map_sql_err)?;
        let quick_check_ok = res.eq_ignore_ascii_case("ok");
        let size_bytes = std::fs::metadata(dest_path)
            .map_err(|e| StorageError::Backend(format!("stat backup: {e}")))?
            .len();
        Ok(BackupReport {
            dest_path: dest_str.to_string(),
            size_bytes,
            quick_check_ok,
        })
    }

    fn export_snapshot(&self, project_id: &ProjectId) -> StorageResult<ProjectSnapshot> {
        let exported_at_ms = clock::now_ms();
        self.inner.pool.read_mut(|conn| {
            let tx = conn.transaction().map_err(map_sql_err)?;
            let project = tx
                .query_row(
                    "SELECT * FROM projects WHERE id = ?1",
                    [&project_id.0],
                    row_to_project,
                )
                .map_err(map_sql_err)?;

            let principals = {
                let mut st = tx
                    .prepare("SELECT * FROM principals ORDER BY created_at_ms ASC")
                    .map_err(map_sql_err)?;
                st.query_map([], row_to_principal)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let milestones = {
                let mut st = tx
                    .prepare("SELECT * FROM milestones WHERE project_id = ?1 ORDER BY num ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_milestone)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let epics = {
                let mut st = tx
                    .prepare("SELECT * FROM epics WHERE project_id = ?1 ORDER BY num ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_epic)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let tasks = {
                let mut st = tx
                    .prepare("SELECT * FROM tasks WHERE project_id = ?1 ORDER BY task_num ASC, COALESCE(sub_num, 0) ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_task)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let dependencies = {
                let mut st = tx
                    .prepare("SELECT * FROM task_dependencies WHERE project_id = ?1 ORDER BY created_at_ms ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_dep)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let state_spans = {
                let mut st = tx
                    .prepare("SELECT * FROM task_state_spans WHERE project_id = ?1 ORDER BY started_at_ms ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_span)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let scope_ledger = {
                let mut st = tx
                    .prepare("SELECT * FROM scope_ledger WHERE project_id = ?1 ORDER BY created_at_ms ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_scope_ledger)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let capsules = {
                let mut st = tx
                    .prepare("SELECT * FROM context_capsules WHERE project_id = ?1 ORDER BY created_at_ms ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_capsule)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let questions = {
                let mut st = tx
                    .prepare("SELECT * FROM questions WHERE project_id = ?1 ORDER BY num ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_question)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let pick_history = {
                let mut st = tx
                    .prepare("SELECT * FROM pick_history WHERE project_id = ?1 ORDER BY created_at_ms ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_pick_history)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let decisions = {
                let mut st = tx
                    .prepare("SELECT * FROM decisions WHERE project_id = ?1 ORDER BY num ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_decision)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let approvals = {
                let mut st = tx
                    .prepare("SELECT * FROM approvals WHERE project_id = ?1 ORDER BY created_at_ms ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_approval)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let rooms = {
                let mut st = tx
                    .prepare("SELECT * FROM rooms WHERE project_id = ?1 ORDER BY created_at_ms ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_room)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let threads = {
                let mut st = tx
                    .prepare("SELECT * FROM threads WHERE project_id = ?1 ORDER BY created_at_ms ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_thread)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let thread_subscriptions = {
                let mut st = tx
                    .prepare(
                        "SELECT s.* FROM thread_subscriptions s
                         JOIN threads t ON t.id = s.thread_id
                         WHERE t.project_id = ?1
                         ORDER BY s.created_at_ms ASC",
                    )
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_subscription)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let messages = {
                let mut st = tx
                    .prepare("SELECT * FROM messages WHERE project_id = ?1 ORDER BY created_at_ms ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_message)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };
            let events = {
                let mut st = tx
                    .prepare("SELECT * FROM events WHERE project_id = ?1 ORDER BY seq ASC")
                    .map_err(map_sql_err)?;
                st.query_map([&project_id.0], row_to_event)
                    .map_err(map_sql_err)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(map_sql_err)?
            };

            Ok(ProjectSnapshot {
                schema_version: 1,
                exported_at_ms,
                project,
                principals,
                milestones,
                epics,
                tasks,
                dependencies,
                state_spans,
                scope_ledger,
                capsules,
                questions,
                pick_history,
                decisions,
                approvals,
                rooms,
                threads,
                thread_subscriptions,
                messages,
                events,
            })
        })
    }

    fn import_snapshot(
        &self,
        _actor: &ActorContext,
        snapshot: &ProjectSnapshot,
    ) -> StorageResult<Project> {
        let pid = snapshot.project.id.clone();
        self.inner.pool.write_tx(|tx| {
            // Upsert principals (ignoring handle collisions with existing rows)
            for p in &snapshot.principals {
                tx.execute(
                    "INSERT OR IGNORE INTO principals (
                        id, kind, handle, display_name, owner_principal_id, color,
                        active, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        p.id.0,
                        p.kind.as_str(),
                        p.handle,
                        p.display_name,
                        p.owner_principal_id.as_ref().map(|o| o.0.as_str()),
                        p.color.as_deref(),
                        if p.active { 1i64 } else { 0i64 },
                        p.created_at_ms,
                        p.updated_at_ms,
                    ],
                )
                .map_err(map_sql_err)?;
            }

            let max_ms = snapshot.milestones.iter().map(|m| m.num).max().unwrap_or(0) as i64;
            let max_ep = snapshot.epics.iter().map(|e| e.num).max().unwrap_or(0) as i64;
            let max_tk = snapshot.tasks.iter().map(|t| t.task_num).max().unwrap_or(0) as i64;
            let max_q = snapshot.questions.iter().map(|q| q.num).max().unwrap_or(0) as i64;
            let max_d = snapshot.decisions.iter().map(|d| d.num).max().unwrap_or(0) as i64;
            let max_seq = snapshot.events.iter().map(|e| e.seq).max().unwrap_or(0);

            tx.execute(
                "INSERT INTO projects (
                    id, slug, name, description, root_path, git_remote, code_mode,
                    paused, paused_reason, paused_at_ms, patrol_interval_secs,
                    inbound_trust_policy, max_gate_retries,
                    next_milestone_num, next_epic_num, next_task_num,
                    next_question_num, next_decision_num, next_seq,
                    version, created_at_ms, updated_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22)",
                params![
                    pid.0,
                    snapshot.project.slug,
                    snapshot.project.name,
                    snapshot.project.description,
                    snapshot.project.root_path.as_deref(),
                    snapshot.project.git_remote.as_deref(),
                    snapshot.project.code_mode.as_str(),
                    if snapshot.project.paused { 1i64 } else { 0i64 },
                    snapshot.project.paused_reason.as_deref(),
                    snapshot.project.paused_at_ms,
                    snapshot.project.patrol_interval_secs,
                    snapshot.project.inbound_trust_policy.as_str(),
                    snapshot.project.max_gate_retries as i64,
                    max_ms,
                    max_ep,
                    max_tk,
                    max_q,
                    max_d,
                    max_seq,
                    snapshot.project.version,
                    snapshot.project.created_at_ms,
                    snapshot.project.updated_at_ms,
                ],
            )
            .map_err(map_sql_err)?;

            // Remap child IDs cleanly if re-importing into the same DB as original project
            let mut ms_map: HashMap<String, String> = HashMap::new();
            for m in &snapshot.milestones {
                let new_id = estado_core::ids::MilestoneId::new().0;
                ms_map.insert(m.id.0.clone(), new_id.clone());
                tx.execute(
                    "INSERT INTO milestones (
                        id, project_id, num, slug, title, description, target_date,
                        status, sort_order, version, created_at_ms, updated_at_ms, closed_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                    params![
                        new_id,
                        pid.0,
                        m.num as i64,
                        m.slug,
                        m.title,
                        m.description,
                        m.target_date.as_deref(),
                        m.status.as_str(),
                        m.sort_order,
                        m.version,
                        m.created_at_ms,
                        m.updated_at_ms,
                        m.closed_at_ms,
                    ],
                )
                .map_err(map_sql_err)?;
            }

            let mut epic_map: HashMap<String, String> = HashMap::new();
            for e in &snapshot.epics {
                let new_id = estado_core::ids::EpicId::new().0;
                epic_map.insert(e.id.0.clone(), new_id.clone());
                let mapped_ms = e.milestone_id.as_ref().and_then(|m| ms_map.get(&m.0));
                tx.execute(
                    "INSERT INTO epics (
                        id, project_id, num, milestone_id, title, outcome, description,
                        status, priority, sort_order, version, created_at_ms, updated_at_ms, closed_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                    params![
                        new_id,
                        pid.0,
                        e.num as i64,
                        mapped_ms.map(String::as_str),
                        e.title,
                        e.outcome,
                        e.description,
                        e.status.as_str(),
                        e.priority as i64,
                        e.sort_order,
                        e.version,
                        e.created_at_ms,
                        e.updated_at_ms,
                        e.closed_at_ms,
                    ],
                )
                .map_err(map_sql_err)?;
            }

            let mut task_map: HashMap<String, String> = HashMap::new();
            for t in &snapshot.tasks {
                task_map.insert(t.id.0.clone(), estado_core::ids::TaskId::new().0);
            }
            for t in &snapshot.tasks {
                let new_id = &task_map[&t.id.0];
                let mapped_epic = t.epic_id.as_ref().and_then(|e| epic_map.get(&e.0));
                let mapped_ms = t.milestone_id.as_ref().and_then(|m| ms_map.get(&m.0));
                let mapped_parent = t.parent_task_id.as_ref().and_then(|p| task_map.get(&p.0));
                let tags = to_json_str(&t.area_tags)?;
                tx.execute(
                    "INSERT INTO tasks (
                        id, project_id, epic_id, milestone_id, parent_task_id,
                        task_num, sub_num, next_sub_num, code, title, description,
                        status, priority, size, size_weight, area_tags_json, pct,
                        status_msg, stall_reason, stall_question_id,
                        assignee_principal_id, created_by_principal_id,
                        active_ms_accum, blocked_ms_accum, pace_drift_level,
                        branch, commit_sha, pr_url, no_commit,
                        review_cycle, harness_retry_count,
                        completed_at_ms, deleted_at_ms, version, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33, ?34, ?35)",
                    params![
                        new_id,
                        pid.0,
                        mapped_epic.map(String::as_str),
                        mapped_ms.map(String::as_str),
                        mapped_parent.map(String::as_str),
                        t.task_num as i64,
                        t.sub_num.map(|n| n as i64),
                        t.code,
                        t.title,
                        t.description,
                        t.status.as_str(),
                        t.priority as i64,
                        t.size.as_str(),
                        t.size.weight() as i64,
                        tags,
                        t.pct as i64,
                        t.status_msg.as_deref(),
                        t.stall_reason.as_deref(),
                        t.stall_question_id.as_ref().map(|q| q.0.as_str()),
                        t.assignee_principal_id.as_ref().map(|p| p.0.as_str()),
                        t.created_by_principal_id.as_ref().map(|p| p.0.as_str()),
                        t.active_ms_accum,
                        t.blocked_ms_accum,
                        t.pace_drift_level as i64,
                        t.branch.as_deref(),
                        t.commit_sha.as_deref(),
                        t.pr_url.as_deref(),
                        if t.no_commit { 1i64 } else { 0i64 },
                        t.review_cycle as i64,
                        t.harness_retry_count as i64,
                        t.completed_at_ms,
                        t.deleted_at_ms,
                        t.version,
                        t.created_at_ms,
                        t.updated_at_ms,
                    ],
                )
                .map_err(map_sql_err)?;
            }

            for d in &snapshot.dependencies {
                if let (Some(t1), Some(t2)) = (
                    task_map.get(&d.task_id.0),
                    task_map.get(&d.depends_on_task_id.0),
                ) {
                    tx.execute(
                        "INSERT OR IGNORE INTO task_dependencies (project_id, task_id, depends_on_task_id, created_at_ms)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![pid.0, t1, t2, d.created_at_ms],
                    )
                    .map_err(map_sql_err)?;
                }
            }

            for r in &snapshot.rooms {
                let new_rid = estado_core::ids::RoomId::new().0;
                tx.execute(
                    "INSERT INTO rooms (
                        id, project_id, slug, name, description, coordinator_watch,
                        archived, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        new_rid,
                        pid.0,
                        r.slug,
                        r.name,
                        r.description,
                        if r.coordinator_watch { 1i64 } else { 0i64 },
                        if r.archived { 1i64 } else { 0i64 },
                        r.created_at_ms,
                        r.updated_at_ms,
                    ],
                )
                .map_err(map_sql_err)?;
            }

            tx.query_row("SELECT * FROM projects WHERE id = ?1", [&pid.0], row_to_project)
                .map_err(map_sql_err)
        })
    }
}

/// Render a `ProjectSnapshot` as newline-delimited JSON (JSONL) with a schema meta header.
pub fn snapshot_to_jsonl(snap: &ProjectSnapshot) -> StorageResult<String> {
    let mut out = String::new();
    let push_line = |out: &mut String, kind: &str, val: serde_json::Value| -> StorageResult<()> {
        let line = serde_json::to_string(&serde_json::json!({ "type": kind, "data": val }))
            .map_err(|e| StorageError::Backend(e.to_string()))?;
        out.push_str(&line);
        out.push('\n');
        Ok(())
    };
    push_line(
        &mut out,
        "meta",
        serde_json::json!({
            "schema_version": snap.schema_version,
            "exported_at_ms": snap.exported_at_ms,
        }),
    )?;
    push_line(
        &mut out,
        "project",
        serde_json::to_value(&snap.project).unwrap(),
    )?;
    for p in &snap.principals {
        push_line(&mut out, "principal", serde_json::to_value(p).unwrap())?;
    }
    for m in &snap.milestones {
        push_line(&mut out, "milestone", serde_json::to_value(m).unwrap())?;
    }
    for e in &snap.epics {
        push_line(&mut out, "epic", serde_json::to_value(e).unwrap())?;
    }
    for t in &snap.tasks {
        push_line(&mut out, "task", serde_json::to_value(t).unwrap())?;
    }
    for d in &snap.dependencies {
        push_line(&mut out, "dependency", serde_json::to_value(d).unwrap())?;
    }
    for c in &snap.capsules {
        push_line(&mut out, "capsule", serde_json::to_value(c).unwrap())?;
    }
    for q in &snap.questions {
        push_line(&mut out, "question", serde_json::to_value(q).unwrap())?;
    }
    for d in &snap.decisions {
        push_line(&mut out, "decision", serde_json::to_value(d).unwrap())?;
    }
    for r in &snap.rooms {
        push_line(&mut out, "room", serde_json::to_value(r).unwrap())?;
    }
    for e in &snap.events {
        push_line(&mut out, "event", serde_json::to_value(e).unwrap())?;
    }
    Ok(out)
}

/// Render a `ProjectSnapshot` as a self-contained human-readable Markdown dossier.
pub fn snapshot_to_markdown(snap: &ProjectSnapshot) -> String {
    let mut md = String::new();
    md.push_str(&format!(
        "# {} (`{}`)\n\n",
        snap.project.name, snap.project.slug
    ));
    if !snap.project.description.is_empty() {
        md.push_str(&format!("{}\n\n", snap.project.description));
    }
    md.push_str(&format!(
        "- **Code mode:** `{}`\n- **Inbound trust:** `{}`\n- **Exported:** `{}`\n\n",
        snap.project.code_mode.as_str(),
        snap.project.inbound_trust_policy.as_str(),
        clock::format_ms(snap.exported_at_ms),
    ));
    if !snap.milestones.is_empty() {
        md.push_str("## Milestones\n");
        for m in &snap.milestones {
            md.push_str(&format!(
                "- **{}** {} (`{}`)\n",
                m.code(),
                m.title,
                m.status.as_str()
            ));
        }
        md.push('\n');
    }
    if !snap.epics.is_empty() {
        md.push_str("## Epics\n");
        for e in &snap.epics {
            md.push_str(&format!(
                "- **{}** {} — _{}_ (`{}`)\n",
                e.code(),
                e.title,
                e.outcome,
                e.status.as_str()
            ));
        }
        md.push('\n');
    }
    md.push_str("## Tasks\n");
    for t in &snap.tasks {
        if t.deleted_at_ms.is_some() {
            continue;
        }
        let indent = if t.parent_task_id.is_some() { "  " } else { "" };
        md.push_str(&format!(
            "{indent}- **{}** [P{} · {} · `{}` {}%] {}\n",
            t.code,
            t.priority,
            t.size.as_str(),
            t.status.as_str(),
            t.effective_pct(),
            t.title
        ));
    }
    if !snap.questions.is_empty() {
        md.push_str("\n## Questions\n");
        for q in &snap.questions {
            md.push_str(&format!(
                "- **{}** (`{}`) {}\n",
                q.code(),
                q.state.as_str(),
                q.title
            ));
        }
    }
    if !snap.decisions.is_empty() {
        md.push_str("\n## Decisions\n");
        for d in &snap.decisions {
            md.push_str(&format!(
                "- **{}** (`{}`) {}\n",
                d.code(),
                d.status.as_str(),
                d.title
            ));
        }
    }
    md
}
