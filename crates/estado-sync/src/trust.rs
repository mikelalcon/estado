//! Strict Inbound Trust Allowlist & Human-Only Quarantine Air-Gap.
//!
//! Every external issue, edit, or comment MUST pass [`evaluate_inbound_trust`] before
//! touching canonical Estado tables, FTS5, or agent inboxes. Untrusted content is
//! isolated in `sync_quarantine` and is strictly unreadable by agent principals/tokens.

use crate::error::{SyncError, SyncResult};
use crate::store::{CallerAuth, QuarantineItem, QuarantineStatus, SyncStore};
use estado_core::domain::{ActorContext, EntityKind, InboundTrustPolicy, TaskSize};
use estado_core::ids::{MessageId, PrincipalId, ProjectId, TaskId};
use estado_core::storage::{CreateTaskInput, PostMessageInput, Storage};
use serde::{Deserialize, Serialize};

/// Immutable external identity metadata attached to an inbound issue, edit, or comment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InboundAuthor {
    pub provider: String,
    /// Immutable provider user ID (e.g., GitHub numeric databaseId, NOT mutable handle).
    pub external_user_id: String,
    pub external_handle: Option<String>,
    /// Actual last editor's immutable external user ID (e.g., from GitHub GraphQL `userContentEdits`).
    /// When `Some(ed)` differs from `external_user_id`, the editor must ALSO satisfy trust policy.
    pub editor_external_user_id: Option<String>,
    /// True when the provider reports the author is a repository collaborator/member/owner.
    pub is_repo_collaborator: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrustDecision {
    Allow { principal_id: Option<PrincipalId> },
    DropOutboundOnly,
    Quarantine { reason: String },
}

fn find_active_project_member(
    storage: &dyn Storage,
    project_id: &ProjectId,
    provider: &str,
    external_user_id: &str,
) -> SyncResult<Option<PrincipalId>> {
    let Some(principal) = storage.find_principal_by_external(provider, external_user_id)? else {
        return Ok(None);
    };
    if !principal.active {
        return Ok(None);
    }
    let Some(_membership) = storage.get_membership(project_id, &principal.id)? else {
        return Ok(None);
    };
    Ok(Some(principal.id))
}

/// Evaluate whether an inbound external item is allowed to mutate canonical Estado state.
pub fn evaluate_inbound_trust(
    policy: InboundTrustPolicy,
    project_id: &ProjectId,
    author: &InboundAuthor,
    storage: &dyn Storage,
) -> SyncResult<TrustDecision> {
    match policy {
        InboundTrustPolicy::OutboundOnly => Ok(TrustDecision::DropOutboundOnly),
        InboundTrustPolicy::ProjectMembersOnly => {
            let Some(author_pid) = find_active_project_member(
                storage,
                project_id,
                &author.provider,
                &author.external_user_id,
            )?
            else {
                return Ok(TrustDecision::Quarantine {
                    reason: format!(
                        "external author {}:{} is not an active project member",
                        author.provider, author.external_user_id
                    ),
                });
            };

            if let Some(editor_uid) = author.editor_external_user_id.as_deref()
                && editor_uid != author.external_user_id
                && find_active_project_member(storage, project_id, &author.provider, editor_uid)?
                    .is_none()
            {
                return Ok(TrustDecision::Quarantine {
                    reason: format!(
                        "external editor {}:{} is not an active project member",
                        author.provider, editor_uid
                    ),
                });
            }

            Ok(TrustDecision::Allow {
                principal_id: Some(author_pid),
            })
        }
        InboundTrustPolicy::RepoCollaborators => {
            let author_pid = find_active_project_member(
                storage,
                project_id,
                &author.provider,
                &author.external_user_id,
            )?;

            if let Some(editor_uid) = author.editor_external_user_id.as_deref()
                && editor_uid != author.external_user_id
                && find_active_project_member(storage, project_id, &author.provider, editor_uid)?
                    .is_none()
            {
                return Ok(TrustDecision::Quarantine {
                    reason: format!(
                        "external editor {}:{} is untrusted (not a verified project member)",
                        author.provider, editor_uid
                    ),
                });
            }

            if let Some(pid) = author_pid {
                return Ok(TrustDecision::Allow {
                    principal_id: Some(pid),
                });
            }

            if author.is_repo_collaborator {
                return Ok(TrustDecision::Allow { principal_id: None });
            }

            Ok(TrustDecision::Quarantine {
                reason: format!(
                    "external author {}:{} is neither a project member nor a repository collaborator",
                    author.provider, author.external_user_id
                ),
            })
        }
    }
}

/// Human-only quarantine listing (enforces the agent air-gap).
pub fn list_quarantine_for_human(
    sync_store: &SyncStore,
    caller: &CallerAuth,
    project_id: &ProjectId,
    status: Option<QuarantineStatus>,
) -> SyncResult<Vec<QuarantineItem>> {
    sync_store.list_quarantine(caller, project_id, status)
}

/// Human-only quarantine dismissal (enforces the agent air-gap).
pub fn dismiss_quarantine_item(
    sync_store: &SyncStore,
    caller: &CallerAuth,
    quarantine_id: &str,
) -> SyncResult<QuarantineItem> {
    sync_store.decide_quarantine(caller, quarantine_id, QuarantineStatus::Dismissed)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromotedQuarantineResult {
    pub item: QuarantineItem,
    pub created_task_id: Option<TaskId>,
    pub posted_message_id: Option<MessageId>,
}

/// Explicitly promote a quarantined external payload into canonical Estado storage.
/// Strictly requires a human caller (`PrincipalKind::Human` + non-agent credential).
pub fn promote_quarantine_item(
    sync_store: &SyncStore,
    storage: &dyn Storage,
    caller: &CallerAuth,
    quarantine_id: &str,
    actor: &ActorContext,
) -> SyncResult<PromotedQuarantineResult> {
    caller.ensure_human()?;
    let item = sync_store.get_quarantine(caller, quarantine_id)?;
    if item.status != QuarantineStatus::Pending {
        return Err(SyncError::Validation(format!(
            "quarantine item {quarantine_id} is already {}",
            item.status.as_str()
        )));
    }

    let mut created_task_id = None;
    let mut posted_message_id = None;

    match item.payload_kind.as_str() {
        "comment" => {
            let body = item
                .payload_json
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let author_label = item
                .external_author_handle
                .as_deref()
                .unwrap_or(&item.external_author_id);
            let formatted_body = format!(
                "[Promoted external comment from {author_label} ({})]\n\n{body}",
                item.external_url
            );
            if let Some(task_id_str) = item.payload_json.get("task_id").and_then(|v| v.as_str()) {
                let thread = storage.ensure_entity_thread(
                    actor,
                    &item.project_id,
                    EntityKind::Task,
                    task_id_str,
                )?;
                let msg = storage.post_message(
                    actor,
                    PostMessageInput {
                        project_id: item.project_id.clone(),
                        thread_id: thread.id,
                        body: formatted_body,
                        mentions: vec![],
                        reply_to_message_id: None,
                        on_behalf_of_principal_id: None,
                    },
                )?;
                posted_message_id = Some(msg.id);
            } else {
                let task = storage.create_task(
                    actor,
                    CreateTaskInput {
                        project_id: item.project_id.clone(),
                        epic_id: None,
                        milestone_id: None,
                        title: format!("Promoted comment from {author_label}"),
                        description: formatted_body,
                        priority: 2,
                        size: TaskSize::M,
                        area_tags: vec!["external-promoted".into()],
                        assignee_principal_id: None,
                    },
                )?;
                created_task_id = Some(task.id);
            }
        }
        _ => {
            let title = item
                .payload_json
                .get("title")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("Promoted external issue")
                .to_string();
            let description = item
                .payload_json
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let task = storage.create_task(
                actor,
                CreateTaskInput {
                    project_id: item.project_id.clone(),
                    epic_id: None,
                    milestone_id: None,
                    title,
                    description,
                    priority: 2,
                    size: TaskSize::M,
                    area_tags: vec!["external-promoted".into()],
                    assignee_principal_id: None,
                },
            )?;
            created_task_id = Some(task.id);
        }
    }

    let decided =
        sync_store.decide_quarantine(caller, quarantine_id, QuarantineStatus::Promoted)?;
    Ok(PromotedQuarantineResult {
        item: decided,
        created_task_id,
        posted_message_id,
    })
}
