//! Bidirectional Sync Engine: Push/Poll workers, 3-way conflict resolution,
//! echo-loop suppression, and Harness Gate safety clamp.

use crate::connector::{
    ExternalIssueState, PushCommentOutcome, PushCommentRequest, PushIssueRequest, SyncConnector,
};
use crate::error::SyncResult;
use crate::managed_block::{
    DEFAULT_MANAGED_MAX_BYTES, content_hash, extract_estado_message_id, format_comment_with_marker,
    splice_managed_block, strip_managed_block,
};
use crate::redactor::{RedactingConnector, RedactionReport, redact_secrets};
use crate::store::{InsertQuarantineInput, SyncStore, UpsertExternalLinkInput};
use crate::trust::{TrustDecision, evaluate_inbound_trust};
use estado_core::domain::{ActorContext, ContextCapsule, EntityKind, Task, TaskSize, TaskStatus};
use estado_core::ids::{ProjectId, TaskId};
use estado_core::storage::{
    CreateTaskInput, PostMessageInput, Storage, TaskTransition, UpdateTaskPatch,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::str::FromStr;
use std::sync::Arc;

pub const DEFAULT_STREAM_NAME: &str = "issues_and_comments";

/// Three-way scalar state for conflict detection between last-synced base, local, and remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreeWayScalar<T> {
    pub base: T,
    pub local: T,
    pub remote: T,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictPreference {
    PreferLocal,
    PreferRemote,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution<T> {
    Clean(T),
    Conflict {
        chosen: T,
        local: T,
        remote: T,
        field: String,
    },
}

impl<T> Resolution<T> {
    pub fn value(&self) -> &T {
        match self {
            Self::Clean(v) => v,
            Self::Conflict { chosen, .. } => chosen,
        }
    }

    pub fn into_value(self) -> T {
        match self {
            Self::Clean(v) => v,
            Self::Conflict { chosen, .. } => chosen,
        }
    }
}

/// Deterministic 3-way merge on a single scalar field.
pub fn resolve_three_way<T: PartialEq + Clone>(
    field: &str,
    tri: ThreeWayScalar<T>,
    preference: ConflictPreference,
) -> Resolution<T> {
    if tri.local == tri.remote {
        return Resolution::Clean(tri.local);
    }
    if tri.local == tri.base {
        return Resolution::Clean(tri.remote);
    }
    if tri.remote == tri.base {
        return Resolution::Clean(tri.local);
    }
    let chosen = match preference {
        ConflictPreference::PreferLocal => tri.local.clone(),
        ConflictPreference::PreferRemote => tri.remote.clone(),
    };
    Resolution::Conflict {
        chosen,
        local: tri.local,
        remote: tri.remote,
        field: field.to_string(),
    }
}

/// Harness Safety Clamp: when an external tracker transitions an issue to `Done` while
/// local harness gates remain unsatisfied, clamp the canonical target status to `InReview`.
/// Returns `(effective_status, was_clamped)`.
pub fn clamp_remote_status(
    remote_target: TaskStatus,
    has_unsatisfied_harness_gates: bool,
) -> (TaskStatus, bool) {
    if remote_target == TaskStatus::Done && has_unsatisfied_harness_gates {
        (TaskStatus::InReview, true)
    } else {
        (remote_target, false)
    }
}

/// Visible conflict record emitted when both local Estado and remote tracker edited the same field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncConflict {
    pub task_id: TaskId,
    pub field: String,
    pub local_value: String,
    pub remote_value: String,
    pub chosen_value: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct BaseSnapshot {
    title: String,
    description: String,
    status: String,
    remote_body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushTaskReport {
    pub task_id: TaskId,
    pub external_id: String,
    pub external_number: Option<u64>,
    pub external_url: String,
    pub skipped_unchanged: bool,
    pub redaction: RedactionReport,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PollReport {
    pub not_modified: bool,
    pub tasks_created: usize,
    pub tasks_updated: usize,
    pub comments_ingested: usize,
    pub quarantined: usize,
    pub dropped_outbound_only: usize,
    pub echo_suppressed: usize,
    pub clamped_to_in_review: usize,
    pub conflicts: Vec<SyncConflict>,
}

/// Format the concise Estado managed Markdown block (`<= 8 KiB` once spliced) for a task.
pub fn format_task_managed_block(task: &Task, capsule: Option<&ContextCapsule>) -> String {
    let mut lines = Vec::new();
    lines.push(format!("### Estado Status — Task `{}`", task.code));
    lines.push(String::new());
    lines.push(format!(
        "- **Status:** `{}` ({}%)",
        task.status.as_str(),
        task.effective_pct()
    ));
    lines.push(format!(
        "- **Priority:** `P{}` · **Size:** `{}`",
        task.priority,
        task.size.as_str()
    ));
    if let Some(branch) = task.branch.as_deref() {
        lines.push(format!("- **Branch:** `{branch}`"));
    }
    if let Some(sha) = task.commit_sha.as_deref() {
        lines.push(format!("- **Commit:** `{sha}`"));
    }
    if let Some(pr) = task.pr_url.as_deref() {
        lines.push(format!("- **PR:** {pr}"));
    }
    if let Some(cap) = capsule {
        if !cap.goal.trim().is_empty() {
            lines.push(String::new());
            lines.push(format!("**Goal:** {}", cap.goal.trim()));
        }
        lines.push(format!(
            "- **Tests:** `{}`{}",
            cap.test_status.as_str(),
            cap.test_summary
                .as_deref()
                .map(|s| format!(" — {s}"))
                .unwrap_or_default()
        ));
        if let Some(note) = cap.checkpoint_note.as_deref()
            && !note.trim().is_empty()
        {
            lines.push(format!("- **Last Checkpoint:** {}", note.trim()));
        }
        if !cap.remaining_steps.is_empty() {
            lines.push(String::new());
            lines.push("**Remaining Steps:**".into());
            for step in &cap.remaining_steps {
                lines.push(format!("- [ ] {step}"));
            }
        }
    }
    lines.join("\n")
}

/// Core bidirectional sync orchestrator binding canonical `Storage` and `SyncStore`.
pub struct SyncEngine {
    storage: Arc<dyn Storage>,
    sync_store: SyncStore,
    sync_actor: ActorContext,
    conflict_preference: ConflictPreference,
}

impl SyncEngine {
    pub fn new(storage: Arc<dyn Storage>, sync_store: SyncStore, sync_actor: ActorContext) -> Self {
        Self {
            storage,
            sync_store,
            sync_actor,
            conflict_preference: ConflictPreference::PreferRemote,
        }
    }

    pub fn with_conflict_preference(mut self, preference: ConflictPreference) -> Self {
        self.conflict_preference = preference;
        self
    }

    pub fn storage(&self) -> &Arc<dyn Storage> {
        &self.storage
    }

    pub fn sync_store(&self) -> &SyncStore {
        &self.sync_store
    }

    /// Push a canonical Estado `Task` (and optional `ContextCapsule`) to an external connector.
    ///
    /// - Always wraps `connector` in [`RedactingConnector`] so outbound secrets cannot leak.
    /// - Splices the managed block (`<= 8 KiB`) preserving human prose byte-for-byte.
    /// - Skips no-op writes when the content hash matches `external_links.last_content_hash`.
    pub async fn push_task<C: SyncConnector>(
        &self,
        connector_id: &str,
        connector: &C,
        project_id: &ProjectId,
        task_id: &TaskId,
        capsule: Option<&ContextCapsule>,
    ) -> SyncResult<PushTaskReport> {
        let task = self.storage.get_task(task_id)?;
        let existing_link =
            self.sync_store
                .get_link_by_entity(connector_id, "task", task.id.as_str())?;

        // Resolve parent external number for GA sub-issues if this is a subtask.
        let parent_external_number = if let Some(parent_id) = &task.parent_task_id {
            self.sync_store
                .get_link_by_entity(connector_id, "task", parent_id.as_str())?
                .and_then(|l| l.external_number)
        } else {
            None
        };

        let existing_remote_body = existing_link
            .as_ref()
            .and_then(|l| serde_json::from_value::<BaseSnapshot>(l.base_snapshot_json.clone()).ok())
            .map(|s| s.remote_body)
            .filter(|b| !b.is_empty())
            .unwrap_or_else(|| task.description.clone());

        let managed_md = format_task_managed_block(&task, capsule);
        let spliced_body = splice_managed_block(
            &existing_remote_body,
            &managed_md,
            DEFAULT_MANAGED_MAX_BYTES,
        );
        let ext_state = task_status_to_external(task.status);

        // Compute both raw and post-redaction hashes so repeat no-op pushes skip cleanly
        // AND subsequent inbound polls recognize our own pushed (redacted) body as an echo.
        let (redacted_title, _) = redact_secrets(&task.title);
        let (redacted_body, _) = redact_secrets(&spliced_body);
        let effective_hash = content_hash(&[&redacted_title, &redacted_body, ext_state.as_str()]);

        if let Some(link) = &existing_link
            && link.last_content_hash == effective_hash
        {
            tracing::debug!(
                connector_id,
                project_id = %project_id.0,
                task_id = %task.id.0,
                external_id = %link.external_id,
                "sync push skipped unchanged task"
            );
            return Ok(PushTaskReport {
                task_id: task.id,
                external_id: link.external_id.clone(),
                external_number: link.external_number,
                external_url: link.external_url.clone(),
                skipped_unchanged: true,
                redaction: RedactionReport::default(),
            });
        }

        let redacting = RedactingConnector::new(connector);
        let outcome = redacting
            .push_issue(PushIssueRequest {
                existing_external_id: existing_link.as_ref().map(|l| l.external_id.clone()),
                existing_external_number: existing_link.as_ref().and_then(|l| l.external_number),
                parent_external_number,
                title: task.title.clone(),
                body: spliced_body,
                state: ext_state,
                labels: task.area_tags.clone(),
            })
            .await?;

        let snapshot = BaseSnapshot {
            title: redacted_title,
            description: strip_managed_block(&redacted_body),
            status: task.status.as_str().to_string(),
            remote_body: redacted_body,
        };

        self.sync_store
            .upsert_external_link(UpsertExternalLinkInput {
                connector_id: connector_id.to_string(),
                project_id: project_id.clone(),
                entity_kind: "task".into(),
                entity_id: task.id.as_str().to_string(),
                external_id: outcome.external_id.clone(),
                external_url: outcome.external_url.clone(),
                external_number: outcome.external_number,
                base_snapshot_json: serde_json::to_value(&snapshot)?,
                last_content_hash: effective_hash,
            })?;

        tracing::info!(
            connector_id,
            project_id = %project_id.0,
            task_id = %task.id.0,
            external_id = %outcome.external_id,
            redacted_count = outcome.redaction.redacted_count,
            "sync push task completed"
        );

        Ok(PushTaskReport {
            task_id: task.id,
            external_id: outcome.external_id,
            external_number: outcome.external_number,
            external_url: outcome.external_url,
            skipped_unchanged: false,
            redaction: outcome.redaction,
        })
    }

    /// Push a canonical message as a dedup-marked external comment through [`RedactingConnector`].
    pub async fn push_comment<C: SyncConnector>(
        &self,
        connector_id: &str,
        connector: &C,
        task_id: &TaskId,
        message_id: &str,
        author_handle: &str,
        body: &str,
    ) -> SyncResult<PushCommentOutcome> {
        let link = self
            .sync_store
            .get_link_by_entity(connector_id, "task", task_id.as_str())?
            .ok_or_else(|| {
                crate::error::SyncError::NotFound(format!(
                    "no external link for task {} on connector {connector_id}",
                    task_id
                ))
            })?;
        let marked = format_comment_with_marker(message_id, author_handle, body);
        let redacting = RedactingConnector::new(connector);
        let outcome = redacting
            .push_comment(PushCommentRequest {
                issue_external_id: link.external_id,
                issue_external_number: link.external_number,
                body: marked,
            })
            .await?;
        tracing::info!(
            connector_id,
            task_id = %task_id.0,
            message_id,
            external_id = %outcome.external_id,
            redacted_count = outcome.redaction.redacted_count,
            "sync push comment completed"
        );
        Ok(outcome)
    }

    /// Poll inbound issue & comment updates through strict trust gating, echo suppression,
    /// 3-way conflict resolution, and the Harness Safety Clamp.
    pub async fn poll_inbound<C, F>(
        &self,
        connector_id: &str,
        connector: &C,
        project_id: &ProjectId,
        has_unsatisfied_harness_gates: F,
    ) -> SyncResult<PollReport>
    where
        C: SyncConnector,
        F: Fn(&TaskId) -> bool,
    {
        let connector_rec = self.sync_store.get_connector(connector_id)?;
        if !connector_rec.enabled {
            return Ok(PollReport::default());
        }

        let cursor = self
            .sync_store
            .get_cursor(connector_id, DEFAULT_STREAM_NAME)?;
        let batch = connector
            .pull_updates(
                cursor.as_ref().and_then(|c| c.cursor_value.as_deref()),
                cursor.as_ref().and_then(|c| c.etag.as_deref()),
            )
            .await?;

        if batch.not_modified {
            tracing::debug!(
                connector_id,
                project_id = %project_id.0,
                "sync pull not modified"
            );
            return Ok(PollReport {
                not_modified: true,
                ..PollReport::default()
            });
        }

        let mut report = PollReport::default();
        let policy = connector_rec.inbound_trust_policy;

        // 1. Process issues
        for issue in batch.issues {
            match evaluate_inbound_trust(policy, project_id, &issue.author, self.storage.as_ref())?
            {
                TrustDecision::DropOutboundOnly => {
                    report.dropped_outbound_only += 1;
                    continue;
                }
                TrustDecision::Quarantine { reason } => {
                    tracing::warn!(
                        connector_id,
                        project_id = %project_id.0,
                        external_id = %issue.external_id,
                        payload_kind = "issue",
                        reason = %reason,
                        "sync inbound issue quarantined"
                    );
                    self.sync_store.insert_quarantine(InsertQuarantineInput {
                        connector_id: connector_id.to_string(),
                        project_id: project_id.clone(),
                        external_id: issue.external_id,
                        external_url: issue.external_url,
                        external_author_id: issue.author.external_user_id,
                        external_author_handle: issue.author.external_handle,
                        payload_kind: "issue".into(),
                        payload_json: json!({
                            "title": issue.title,
                            "body": issue.body,
                            "state": issue.state.as_str(),
                            "external_number": issue.external_number,
                            "editor_external_user_id": issue.author.editor_external_user_id,
                        }),
                        reason,
                    })?;
                    report.quarantined += 1;
                    continue;
                }
                TrustDecision::Allow { principal_id } => {
                    let effective_actor = principal_id
                        .map(ActorContext::human)
                        .unwrap_or_else(|| self.sync_actor.clone());
                    let remote_hash =
                        content_hash(&[&issue.title, &issue.body, issue.state.as_str()]);

                    if let Some(link) = self
                        .sync_store
                        .get_link_by_external(connector_id, &issue.external_id)?
                    {
                        if link.last_content_hash == remote_hash {
                            report.echo_suppressed += 1;
                            continue;
                        }
                        let task_id = TaskId::from(link.entity_id.clone());
                        let task = self.storage.get_task(&task_id)?;
                        let base: BaseSnapshot =
                            serde_json::from_value(link.base_snapshot_json.clone())
                                .unwrap_or_default();
                        let base_status =
                            TaskStatus::from_str(&base.status).unwrap_or(TaskStatus::Defined);
                        let remote_desc = strip_managed_block(&issue.body);
                        let remote_status = external_state_to_task_status(issue.state, task.status);

                        let title_res = resolve_three_way(
                            "title",
                            ThreeWayScalar {
                                base: base.title.clone(),
                                local: task.title.clone(),
                                remote: issue.title.clone(),
                            },
                            self.conflict_preference,
                        );
                        let desc_res = resolve_three_way(
                            "description",
                            ThreeWayScalar {
                                base: base.description.clone(),
                                local: task.description.clone(),
                                remote: remote_desc.clone(),
                            },
                            self.conflict_preference,
                        );
                        let status_res = resolve_three_way(
                            "status",
                            ThreeWayScalar {
                                base: base_status,
                                local: task.status,
                                remote: remote_status,
                            },
                            self.conflict_preference,
                        );

                        let mut task_conflicts = Vec::new();
                        if let Resolution::Conflict {
                            chosen,
                            local,
                            remote,
                            field,
                        } = &title_res
                        {
                            task_conflicts.push(SyncConflict {
                                task_id: task.id.clone(),
                                field: field.clone(),
                                local_value: local.clone(),
                                remote_value: remote.clone(),
                                chosen_value: chosen.clone(),
                            });
                        }
                        if let Resolution::Conflict {
                            chosen,
                            local,
                            remote,
                            field,
                        } = &desc_res
                        {
                            task_conflicts.push(SyncConflict {
                                task_id: task.id.clone(),
                                field: field.clone(),
                                local_value: local.clone(),
                                remote_value: remote.clone(),
                                chosen_value: chosen.clone(),
                            });
                        }
                        if let Resolution::Conflict {
                            chosen,
                            local,
                            remote,
                            field,
                        } = &status_res
                        {
                            task_conflicts.push(SyncConflict {
                                task_id: task.id.clone(),
                                field: field.clone(),
                                local_value: local.as_str().into(),
                                remote_value: remote.as_str().into(),
                                chosen_value: chosen.as_str().into(),
                            });
                        }

                        let new_title = title_res.into_value();
                        let new_desc = desc_res.into_value();
                        let resolved_status = status_res.into_value();

                        // Apply Harness Safety Clamp before mutating canonical task status.
                        let (final_status, was_clamped) = clamp_remote_status(
                            resolved_status,
                            has_unsatisfied_harness_gates(&task.id),
                        );
                        if was_clamped {
                            tracing::warn!(
                                connector_id,
                                project_id = %project_id.0,
                                task_id = %task.id.0,
                                "harness safety clamp held remote Done at InReview"
                            );
                            report.clamped_to_in_review += 1;
                        }

                        let mut cur_task = task;
                        if new_title != cur_task.title || new_desc != cur_task.description {
                            cur_task = self.storage.update_task(
                                &effective_actor,
                                &cur_task.id,
                                UpdateTaskPatch {
                                    title: Some(new_title.clone()),
                                    description: Some(new_desc.clone()),
                                    ..UpdateTaskPatch::default()
                                },
                                cur_task.version,
                            )?;
                        }

                        if final_status != cur_task.status {
                            cur_task = self.apply_status_transition(
                                &effective_actor,
                                &cur_task,
                                final_status,
                                was_clamped,
                            )?;
                        }

                        // Log any 3-way conflicts visibly on the task entity thread timeline.
                        if !task_conflicts.is_empty() {
                            let conflict_fields: Vec<&str> =
                                task_conflicts.iter().map(|c| c.field.as_str()).collect();
                            tracing::warn!(
                                connector_id,
                                project_id = %project_id.0,
                                task_id = %cur_task.id.0,
                                conflict_count = task_conflicts.len(),
                                fields = ?conflict_fields,
                                "sync 3-way conflict detected"
                            );
                            let thread = self.storage.ensure_entity_thread(
                                &effective_actor,
                                project_id,
                                EntityKind::Task,
                                cur_task.id.as_str(),
                            )?;
                            let summary = task_conflicts
                                .iter()
                                .map(|c| {
                                    format!(
                                        "- `{}`: local={:?} vs remote={:?} -> chose {:?}",
                                        c.field, c.local_value, c.remote_value, c.chosen_value
                                    )
                                })
                                .collect::<Vec<_>>()
                                .join("\n");
                            self.storage.post_message(
                                &effective_actor,
                                PostMessageInput {
                                    project_id: project_id.clone(),
                                    thread_id: thread.id,
                                    body: format!(
                                        "[SyncConflict] Detected 3-way conflict:\n{summary}"
                                    ),
                                    mentions: vec![],
                                    reply_to_message_id: None,
                                    on_behalf_of_principal_id: None,
                                },
                            )?;
                            report.conflicts.extend(task_conflicts);
                        }

                        let new_snapshot = BaseSnapshot {
                            title: cur_task.title.clone(),
                            description: cur_task.description.clone(),
                            status: cur_task.status.as_str().to_string(),
                            remote_body: issue.body.clone(),
                        };
                        self.sync_store
                            .upsert_external_link(UpsertExternalLinkInput {
                                connector_id: connector_id.to_string(),
                                project_id: project_id.clone(),
                                entity_kind: "task".into(),
                                entity_id: cur_task.id.as_str().to_string(),
                                external_id: issue.external_id,
                                external_url: issue.external_url,
                                external_number: issue.external_number,
                                base_snapshot_json: serde_json::to_value(&new_snapshot)?,
                                last_content_hash: remote_hash,
                            })?;
                        report.tasks_updated += 1;
                    } else {
                        // New trusted external issue -> create canonical Task.
                        let clean_desc = strip_managed_block(&issue.body);
                        let mut task = self.storage.create_task(
                            &effective_actor,
                            CreateTaskInput {
                                project_id: project_id.clone(),
                                epic_id: None,
                                milestone_id: None,
                                title: issue.title.clone(),
                                description: clean_desc.clone(),
                                priority: 2,
                                size: TaskSize::M,
                                area_tags: issue.labels.clone(),
                                assignee_principal_id: None,
                            },
                        )?;

                        if issue.state == ExternalIssueState::Closed {
                            let (final_status, was_clamped) = clamp_remote_status(
                                TaskStatus::Done,
                                has_unsatisfied_harness_gates(&task.id),
                            );
                            if was_clamped {
                                tracing::warn!(
                                    connector_id,
                                    project_id = %project_id.0,
                                    task_id = %task.id.0,
                                    "harness safety clamp held new closed remote issue at InReview"
                                );
                                report.clamped_to_in_review += 1;
                            }
                            task = self.apply_status_transition(
                                &effective_actor,
                                &task,
                                final_status,
                                was_clamped,
                            )?;
                        }

                        let snapshot = BaseSnapshot {
                            title: task.title.clone(),
                            description: task.description.clone(),
                            status: task.status.as_str().to_string(),
                            remote_body: issue.body.clone(),
                        };
                        self.sync_store
                            .upsert_external_link(UpsertExternalLinkInput {
                                connector_id: connector_id.to_string(),
                                project_id: project_id.clone(),
                                entity_kind: "task".into(),
                                entity_id: task.id.as_str().to_string(),
                                external_id: issue.external_id,
                                external_url: issue.external_url,
                                external_number: issue.external_number,
                                base_snapshot_json: serde_json::to_value(&snapshot)?,
                                last_content_hash: remote_hash,
                            })?;
                        report.tasks_created += 1;
                    }
                }
            }
        }

        // 2. Process comments
        for comment in batch.comments {
            match evaluate_inbound_trust(
                policy,
                project_id,
                &comment.author,
                self.storage.as_ref(),
            )? {
                TrustDecision::DropOutboundOnly => {
                    report.dropped_outbound_only += 1;
                    continue;
                }
                TrustDecision::Quarantine { reason } => {
                    tracing::warn!(
                        connector_id,
                        project_id = %project_id.0,
                        external_id = %comment.external_id,
                        payload_kind = "comment",
                        reason = %reason,
                        "sync inbound comment quarantined"
                    );
                    let linked_task_id = self
                        .sync_store
                        .get_link_by_external(connector_id, &comment.issue_external_id)?
                        .map(|l| l.entity_id);
                    self.sync_store.insert_quarantine(InsertQuarantineInput {
                        connector_id: connector_id.to_string(),
                        project_id: project_id.clone(),
                        external_id: comment.external_id,
                        external_url: comment.external_url,
                        external_author_id: comment.author.external_user_id,
                        external_author_handle: comment.author.external_handle,
                        payload_kind: "comment".into(),
                        payload_json: json!({
                            "issue_external_id": comment.issue_external_id,
                            "task_id": linked_task_id,
                            "body": comment.body,
                        }),
                        reason,
                    })?;
                    report.quarantined += 1;
                    continue;
                }
                TrustDecision::Allow { principal_id } => {
                    // Deterministic echo suppression on self-authored Estado comments
                    if extract_estado_message_id(&comment.body).is_some() {
                        report.echo_suppressed += 1;
                        continue;
                    }
                    // Deduplicate already-ingested external comments by external_id
                    if self
                        .sync_store
                        .get_link_by_external(connector_id, &comment.external_id)?
                        .is_some()
                    {
                        report.echo_suppressed += 1;
                        continue;
                    }
                    let Some(task_link) = self
                        .sync_store
                        .get_link_by_external(connector_id, &comment.issue_external_id)?
                    else {
                        continue;
                    };

                    let effective_actor = principal_id
                        .map(ActorContext::human)
                        .unwrap_or_else(|| self.sync_actor.clone());
                    let thread = self.storage.ensure_entity_thread(
                        &effective_actor,
                        project_id,
                        EntityKind::Task,
                        &task_link.entity_id,
                    )?;
                    let msg = self.storage.post_message(
                        &effective_actor,
                        PostMessageInput {
                            project_id: project_id.clone(),
                            thread_id: thread.id,
                            body: comment.body.clone(),
                            mentions: vec![],
                            reply_to_message_id: None,
                            on_behalf_of_principal_id: None,
                        },
                    )?;

                    self.sync_store
                        .upsert_external_link(UpsertExternalLinkInput {
                            connector_id: connector_id.to_string(),
                            project_id: project_id.clone(),
                            entity_kind: "message".into(),
                            entity_id: msg.id.as_str().to_string(),
                            external_id: comment.external_id,
                            external_url: comment.external_url,
                            external_number: None,
                            base_snapshot_json: json!({}),
                            last_content_hash: content_hash(&[&comment.body]),
                        })?;
                    report.comments_ingested += 1;
                }
            }
        }

        // 3. Persist updated cursor / ETag
        self.sync_store.upsert_cursor(
            connector_id,
            DEFAULT_STREAM_NAME,
            batch.next_cursor.as_deref(),
            batch.next_etag.as_deref(),
        )?;

        tracing::info!(
            connector_id,
            project_id = %project_id.0,
            tasks_created = report.tasks_created,
            tasks_updated = report.tasks_updated,
            comments_ingested = report.comments_ingested,
            quarantined = report.quarantined,
            conflicts = report.conflicts.len(),
            clamped = report.clamped_to_in_review,
            echo_suppressed = report.echo_suppressed,
            dropped_outbound_only = report.dropped_outbound_only,
            "sync pull cycle completed"
        );

        Ok(report)
    }

    /// Background polling worker that periodically calls [`Self::poll_inbound`] until `shutdown` signals `true`.
    pub async fn run_poll_worker<C, F>(
        &self,
        connector_id: &str,
        connector: &C,
        project_id: &ProjectId,
        interval: std::time::Duration,
        mut shutdown: tokio::sync::watch::Receiver<bool>,
        has_unsatisfied_harness_gates: F,
    ) -> SyncResult<Vec<PollReport>>
    where
        C: SyncConnector,
        F: Fn(&TaskId) -> bool,
    {
        let mut reports = Vec::new();
        let mut ticker = tokio::time::interval(interval);
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    if *shutdown.borrow() {
                        break;
                    }
                    let report = self
                        .poll_inbound(connector_id, connector, project_id, &has_unsatisfied_harness_gates)
                        .await?;
                    reports.push(report);
                }
                changed = shutdown.changed() => {
                    if changed.is_err() || *shutdown.borrow() {
                        break;
                    }
                }
            }
        }
        Ok(reports)
    }

    fn apply_status_transition(
        &self,
        actor: &ActorContext,
        task: &Task,
        target: TaskStatus,
        was_clamped: bool,
    ) -> SyncResult<Task> {
        match target {
            TaskStatus::Done => Ok(self.storage.complete_task(
                actor,
                &task.id,
                Some("Synced Done from external tracker".into()),
                true,
            )?),
            TaskStatus::InReview => Ok(self.storage.transition_task(
                actor,
                &task.id,
                TaskTransition::EnterReview {
                    msg: Some(if was_clamped {
                        "Remote Done clamped to InReview (unsatisfied harness gates)".into()
                    } else {
                        "Synced InReview from external tracker".into()
                    }),
                },
                None,
            )?),
            TaskStatus::InProgress => {
                if task.status.is_terminal() {
                    let reopened = self.storage.transition_task(
                        actor,
                        &task.id,
                        TaskTransition::Reopen,
                        None,
                    )?;
                    Ok(self.storage.transition_task(
                        actor,
                        &reopened.id,
                        TaskTransition::Start,
                        None,
                    )?)
                } else if task.status == TaskStatus::Defined {
                    Ok(self.storage.transition_task(
                        actor,
                        &task.id,
                        TaskTransition::Start,
                        None,
                    )?)
                } else {
                    Ok(self.storage.transition_task(
                        actor,
                        &task.id,
                        TaskTransition::Resume {
                            msg: Some("Reopened from external tracker".into()),
                        },
                        None,
                    )?)
                }
            }
            TaskStatus::Cancelled => Ok(self.storage.transition_task(
                actor,
                &task.id,
                TaskTransition::Cancel {
                    reason: "Cancelled from external tracker".into(),
                },
                None,
            )?),
            TaskStatus::Defined => {
                if task.status.is_terminal() {
                    Ok(self.storage.transition_task(
                        actor,
                        &task.id,
                        TaskTransition::Reopen,
                        None,
                    )?)
                } else {
                    Ok(task.clone())
                }
            }
            _ => Ok(task.clone()),
        }
    }
}

fn task_status_to_external(status: TaskStatus) -> ExternalIssueState {
    match status {
        TaskStatus::Done | TaskStatus::Cancelled => ExternalIssueState::Closed,
        TaskStatus::Defined
        | TaskStatus::InProgress
        | TaskStatus::InReview
        | TaskStatus::Stalled
        | TaskStatus::Failed => ExternalIssueState::Open,
    }
}

fn external_state_to_task_status(state: ExternalIssueState, current: TaskStatus) -> TaskStatus {
    match state {
        ExternalIssueState::Closed => TaskStatus::Done,
        ExternalIssueState::Open => {
            if current.is_terminal() {
                TaskStatus::InProgress
            } else {
                current
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_way_resolution_handles_clean_and_conflict() {
        // Only remote changed
        assert_eq!(
            resolve_three_way(
                "title",
                ThreeWayScalar {
                    base: "a",
                    local: "a",
                    remote: "b"
                },
                ConflictPreference::PreferRemote
            ),
            Resolution::Clean("b")
        );
        // Only local changed
        assert_eq!(
            resolve_three_way(
                "title",
                ThreeWayScalar {
                    base: "a",
                    local: "c",
                    remote: "a"
                },
                ConflictPreference::PreferRemote
            ),
            Resolution::Clean("c")
        );
        // Both diverged -> conflict
        assert_eq!(
            resolve_three_way(
                "title",
                ThreeWayScalar {
                    base: "a",
                    local: "c",
                    remote: "b"
                },
                ConflictPreference::PreferRemote
            ),
            Resolution::Conflict {
                chosen: "b",
                local: "c",
                remote: "b",
                field: "title".into()
            }
        );
    }

    #[test]
    fn harness_safety_clamp_clamps_done_to_in_review() {
        assert_eq!(
            clamp_remote_status(TaskStatus::Done, true),
            (TaskStatus::InReview, true)
        );
        assert_eq!(
            clamp_remote_status(TaskStatus::Done, false),
            (TaskStatus::Done, false)
        );
        assert_eq!(
            clamp_remote_status(TaskStatus::InProgress, true),
            (TaskStatus::InProgress, false)
        );
    }
}
