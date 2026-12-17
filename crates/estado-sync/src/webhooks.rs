//! Hosted Webhook HMAC Verification (GitHub & Linear) & Inbound Trust Routing (Phase 5 / 83.2).
//!
//! - Constant-time HMAC-SHA256 verification via `aws_lc_rs::hmac` (`verify_github_signature`,
//!   `verify_linear_signature`)
//! - Strict payload parsers extracting immutable provider user/actor IDs
//! - Idempotent `webhook_deliveries` deduplication
//! - Full routing through [`evaluate_inbound_trust`], human-only `sync_quarantine`,
//!   3-way conflict resolution, echo suppression, and Harness `Done -> InReview` safety clamp.

use crate::connector::{ExternalComment, ExternalIssue, ExternalIssueState};
use crate::engine::{
    ConflictPreference, Resolution, SyncConflict, ThreeWayScalar, clamp_remote_status,
    resolve_three_way,
};
use crate::error::{SyncError, SyncResult};
use crate::linear::LinearStateMap;
use crate::managed_block::{content_hash, extract_estado_message_id, strip_managed_block};
use crate::store::{InsertQuarantineInput, SyncStore, UpsertExternalLinkInput};
use crate::trust::{InboundAuthor, TrustDecision, evaluate_inbound_trust};
use aws_lc_rs::hmac;
use estado_core::domain::{
    ActorContext, EntityKind, InboundTrustPolicy, Task, TaskSize, TaskStatus,
};
use estado_core::ids::{PrincipalId, ProjectId, TaskId};
use estado_core::storage::{
    CreateTaskInput, PostMessageInput, Storage, TaskTransition, UpdateTaskPatch,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::str::FromStr;

// ---------------------------------------------------------------------------
// Constant-time HMAC-SHA256 Verification
// ---------------------------------------------------------------------------

/// Compute lowercase hex HMAC-SHA256 digest of `raw_body` keyed by `secret`.
pub fn compute_hmac_sha256_hex(secret: &str, raw_body: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let tag = hmac::sign(&key, raw_body);
    encode_hex(tag.as_ref())
}

/// Verify a GitHub `X-Hub-Signature-256` header (`sha256=<64-hex-chars>`) in constant time.
pub fn verify_github_signature(secret: &str, raw_body: &[u8], signature_header: &str) -> bool {
    if secret.is_empty() {
        tracing::warn!(
            provider = "github",
            reason = "empty_secret",
            "webhook HMAC signature verification failed"
        );
        return false;
    }
    let trimmed = signature_header.trim();
    let Some(hex_sig) = trimmed.strip_prefix("sha256=") else {
        tracing::warn!(
            provider = "github",
            reason = "missing_sha256_prefix",
            "webhook HMAC signature verification failed"
        );
        return false;
    };
    let ok = verify_hmac_hex(secret, raw_body, hex_sig);
    if !ok {
        tracing::warn!(
            provider = "github",
            reason = "digest_mismatch",
            "webhook HMAC signature verification failed"
        );
    }
    ok
}

/// Verify a Linear `Linear-Signature` header (`<64-hex-chars>`) in constant time.
pub fn verify_linear_signature(secret: &str, raw_body: &[u8], signature_header: &str) -> bool {
    if secret.is_empty() {
        tracing::warn!(
            provider = "linear",
            reason = "empty_secret",
            "webhook HMAC signature verification failed"
        );
        return false;
    }
    let ok = verify_hmac_hex(secret, raw_body, signature_header.trim());
    if !ok {
        tracing::warn!(
            provider = "linear",
            reason = "digest_mismatch",
            "webhook HMAC signature verification failed"
        );
    }
    ok
}

fn verify_hmac_hex(secret: &str, raw_body: &[u8], hex_sig: &str) -> bool {
    let Some(sig_bytes) = decode_hex_32(hex_sig) else {
        return false;
    };
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    hmac::verify(&key, raw_body, &sig_bytes).is_ok()
}

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

fn decode_hex_32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let bytes = s.as_bytes();
    let mut out = [0u8; 32];
    for i in 0..32 {
        let hi = hex_nibble(bytes[i * 2])?;
        let lo = hex_nibble(bytes[i * 2 + 1])?;
        out[i] = (hi << 4) | lo;
    }
    Some(out)
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Webhook Payload Parsing (GitHub & Linear)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedWebhookEvent {
    pub delivery_id: String,
    pub event_kind: String,
    pub issues: Vec<ExternalIssue>,
    pub comments: Vec<ExternalComment>,
}

/// Parse a verified GitHub webhook payload (`issues`, `issue_comment`, `pull_request`),
/// extracting immutable numeric `sender.id` and `user.id` for trust-gate verification.
pub fn parse_github_webhook(
    delivery_id: &str,
    event_name: &str,
    body: &[u8],
) -> SyncResult<ParsedWebhookEvent> {
    let payload: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(
                provider = "github",
                delivery_id,
                event = event_name,
                error = %err,
                "failed to parse github webhook JSON payload"
            );
            return Err(err.into());
        }
    };
    let event = event_name.trim().to_ascii_lowercase();
    let action = payload
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let event_kind = format!("github:{event}:{action}");

    let sender_id = extract_id_at(&payload, "/sender/id");
    let sender_login = payload
        .pointer("/sender/login")
        .and_then(Value::as_str)
        .map(str::to_string);

    let mut issues = Vec::new();
    let mut comments = Vec::new();

    match event.as_str() {
        "issues" => {
            if let Some(issue) = payload.get("issue") {
                let external_id = extract_id_field(issue, "node_id")
                    .or_else(|| extract_id_field(issue, "id"))
                    .ok_or_else(|| {
                        SyncError::Validation("GitHub issues webhook missing issue id".into())
                    })?;
                let external_number = issue.get("number").and_then(Value::as_u64);
                let external_url = issue
                    .get("html_url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let title = issue
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let issue_body = issue
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let state = match issue.get("state").and_then(Value::as_str) {
                    Some("closed") => ExternalIssueState::Closed,
                    _ => ExternalIssueState::Open,
                };
                let labels = extract_github_labels(issue);
                let user_id = extract_id_at(issue, "/user/id")
                    .or_else(|| sender_id.clone())
                    .unwrap_or_default();
                let user_handle = issue
                    .pointer("/user/login")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or(sender_login);
                let is_collab =
                    is_github_collaborator(issue.get("author_association").and_then(Value::as_str));
                issues.push(ExternalIssue {
                    external_id,
                    external_number,
                    external_url,
                    title,
                    body: issue_body,
                    state,
                    labels,
                    parent_external_number: issue
                        .get("parent_issue_number")
                        .and_then(Value::as_u64),
                    author: InboundAuthor {
                        provider: "github".into(),
                        external_user_id: user_id,
                        external_handle: user_handle,
                        editor_external_user_id: sender_id,
                        is_repo_collaborator: is_collab,
                    },
                    updated_at_ms: issue
                        .get("updated_at_ms")
                        .and_then(Value::as_i64)
                        .unwrap_or(0),
                });
            }
        }
        "issue_comment" => {
            if let (Some(issue), Some(comment)) = (payload.get("issue"), payload.get("comment")) {
                let external_id = extract_id_field(comment, "node_id")
                    .or_else(|| extract_id_field(comment, "id"))
                    .ok_or_else(|| {
                        SyncError::Validation(
                            "GitHub issue_comment webhook missing comment id".into(),
                        )
                    })?;
                let issue_external_id = extract_id_field(issue, "node_id")
                    .or_else(|| extract_id_field(issue, "id"))
                    .unwrap_or_default();
                let external_url = comment
                    .get("html_url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let comment_body = comment
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let user_id = extract_id_at(comment, "/user/id")
                    .or_else(|| sender_id.clone())
                    .unwrap_or_default();
                let user_handle = comment
                    .pointer("/user/login")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or(sender_login);
                let is_collab = is_github_collaborator(
                    comment.get("author_association").and_then(Value::as_str),
                );
                comments.push(ExternalComment {
                    external_id,
                    issue_external_id,
                    external_url,
                    body: comment_body,
                    author: InboundAuthor {
                        provider: "github".into(),
                        external_user_id: user_id,
                        external_handle: user_handle,
                        editor_external_user_id: sender_id,
                        is_repo_collaborator: is_collab,
                    },
                    created_at_ms: comment
                        .get("created_at_ms")
                        .and_then(Value::as_i64)
                        .unwrap_or(0),
                    updated_at_ms: comment
                        .get("updated_at_ms")
                        .and_then(Value::as_i64)
                        .unwrap_or(0),
                });
            }
        }
        "pull_request" => {
            if let Some(pr) = payload.get("pull_request") {
                let external_id = extract_id_field(pr, "node_id")
                    .or_else(|| extract_id_field(pr, "id"))
                    .ok_or_else(|| {
                        SyncError::Validation(
                            "GitHub pull_request webhook missing pull_request id".into(),
                        )
                    })?;
                let external_number = pr
                    .get("number")
                    .or_else(|| payload.get("number"))
                    .and_then(Value::as_u64);
                let external_url = pr
                    .get("html_url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let title = pr
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let pr_body = pr
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let merged = pr.get("merged").and_then(Value::as_bool).unwrap_or(false);
                let state = if merged || pr.get("state").and_then(Value::as_str) == Some("closed") {
                    ExternalIssueState::Closed
                } else {
                    ExternalIssueState::Open
                };
                let labels = extract_github_labels(pr);
                let user_id = extract_id_at(pr, "/user/id")
                    .or_else(|| sender_id.clone())
                    .unwrap_or_default();
                let user_handle = pr
                    .pointer("/user/login")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or(sender_login);
                let is_collab =
                    is_github_collaborator(pr.get("author_association").and_then(Value::as_str));
                issues.push(ExternalIssue {
                    external_id,
                    external_number,
                    external_url,
                    title,
                    body: pr_body,
                    state,
                    labels,
                    parent_external_number: None,
                    author: InboundAuthor {
                        provider: "github".into(),
                        external_user_id: user_id,
                        external_handle: user_handle,
                        editor_external_user_id: sender_id,
                        is_repo_collaborator: is_collab,
                    },
                    updated_at_ms: pr.get("updated_at_ms").and_then(Value::as_i64).unwrap_or(0),
                });
            }
        }
        _ => {}
    }

    tracing::debug!(
        provider = "github",
        delivery_id,
        event_kind = %event_kind,
        issues = issues.len(),
        comments = comments.len(),
        "parsed github webhook"
    );
    Ok(ParsedWebhookEvent {
        delivery_id: delivery_id.to_string(),
        event_kind,
        issues,
        comments,
    })
}

/// Parse a verified Linear webhook payload (`Issue` and `Comment`),
/// extracting immutable Linear `actor.id` / `userId` / `creatorId`.
pub fn parse_linear_webhook(delivery_id: &str, body: &[u8]) -> SyncResult<ParsedWebhookEvent> {
    let payload: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(
                provider = "linear",
                delivery_id,
                error = %err,
                "failed to parse linear webhook JSON payload"
            );
            return Err(err.into());
        }
    };
    let entity_type = payload
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("Unknown");
    let action = payload
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    let event_kind = format!(
        "linear:{}:{}",
        entity_type.to_ascii_lowercase(),
        action.to_ascii_lowercase()
    );

    let actor_id = extract_id_at(&payload, "/actor/id");
    let actor_name = payload
        .pointer("/actor/name")
        .or_else(|| payload.pointer("/actor/displayName"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let top_url = payload
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let webhook_ts = payload
        .get("webhookTimestamp")
        .and_then(Value::as_i64)
        .unwrap_or(0);

    let mut issues = Vec::new();
    let mut comments = Vec::new();
    let state_map = LinearStateMap::default();

    if let Some(data) = payload.get("data") {
        match entity_type {
            "Issue" => {
                let external_id = extract_id_field(data, "id").ok_or_else(|| {
                    SyncError::Validation("Linear Issue webhook missing data.id".into())
                })?;
                let external_number = data.get("number").and_then(Value::as_u64);
                let external_url = data
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| top_url.clone());
                let title = data
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let description = data
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let state_name = data
                    .pointer("/state/name")
                    .and_then(Value::as_str)
                    .unwrap_or("Todo");
                let state_type = data.pointer("/state/type").and_then(Value::as_str);
                let state = state_map.linear_state_to_external(state_name, state_type);
                let labels = data
                    .get("labels")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|l| {
                                l.get("name")
                                    .and_then(Value::as_str)
                                    .or_else(|| l.as_str())
                                    .map(str::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                let creator_id = extract_id_field(data, "creatorId")
                    .or_else(|| extract_id_at(data, "/creator/id"))
                    .or_else(|| actor_id.clone())
                    .unwrap_or_default();
                let creator_handle = data
                    .pointer("/creator/name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or(actor_name);
                let editor_id = actor_id.or_else(|| extract_id_field(data, "updatedById"));

                issues.push(ExternalIssue {
                    external_id,
                    external_number,
                    external_url,
                    title,
                    body: description,
                    state,
                    labels,
                    parent_external_number: data.pointer("/parent/number").and_then(Value::as_u64),
                    author: InboundAuthor {
                        provider: "linear".into(),
                        external_user_id: creator_id,
                        external_handle: creator_handle,
                        editor_external_user_id: editor_id,
                        is_repo_collaborator: false,
                    },
                    updated_at_ms: webhook_ts,
                });
            }
            "Comment" => {
                let external_id = extract_id_field(data, "id").ok_or_else(|| {
                    SyncError::Validation("Linear Comment webhook missing data.id".into())
                })?;
                let issue_external_id = extract_id_field(data, "issueId")
                    .or_else(|| extract_id_at(data, "/issue/id"))
                    .unwrap_or_default();
                let external_url = data
                    .get("url")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or(top_url);
                let comment_body = data
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let user_id = extract_id_field(data, "userId")
                    .or_else(|| extract_id_at(data, "/user/id"))
                    .or_else(|| actor_id.clone())
                    .unwrap_or_default();
                let user_handle = data
                    .pointer("/user/name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .or(actor_name);

                comments.push(ExternalComment {
                    external_id,
                    issue_external_id,
                    external_url,
                    body: comment_body,
                    author: InboundAuthor {
                        provider: "linear".into(),
                        external_user_id: user_id,
                        external_handle: user_handle,
                        editor_external_user_id: actor_id,
                        is_repo_collaborator: false,
                    },
                    created_at_ms: webhook_ts,
                    updated_at_ms: webhook_ts,
                });
            }
            _ => {}
        }
    }

    tracing::debug!(
        provider = "linear",
        delivery_id,
        event_kind = %event_kind,
        issues = issues.len(),
        comments = comments.len(),
        "parsed linear webhook"
    );
    Ok(ParsedWebhookEvent {
        delivery_id: delivery_id.to_string(),
        event_kind,
        issues,
        comments,
    })
}

fn extract_id_field(v: &Value, key: &str) -> Option<String> {
    let f = v.get(key)?;
    if let Some(s) = f.as_str() {
        if s.is_empty() {
            None
        } else {
            Some(s.to_string())
        }
    } else {
        f.as_u64().map(|n| n.to_string())
    }
}

fn extract_id_at(v: &Value, pointer: &str) -> Option<String> {
    let f = v.pointer(pointer)?;
    if let Some(s) = f.as_str() {
        if s.is_empty() {
            None
        } else {
            Some(s.to_string())
        }
    } else {
        f.as_u64().map(|n| n.to_string())
    }
}

fn extract_github_labels(obj: &Value) -> Vec<String> {
    obj.get("labels")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|l| {
                    l.get("name")
                        .and_then(Value::as_str)
                        .or_else(|| l.as_str())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn is_github_collaborator(assoc: Option<&str>) -> bool {
    matches!(assoc, Some("OWNER" | "MEMBER" | "COLLABORATOR"))
}

// ---------------------------------------------------------------------------
// Idempotent Webhook Processing through the Strict Trust Boundary
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum WebhookOutcome {
    Duplicate {
        delivery_id: String,
    },
    Processed {
        delivery_id: String,
        event_kind: String,
        tasks_created: usize,
        tasks_updated: usize,
        comments_ingested: usize,
        quarantined: usize,
        dropped_outbound_only: usize,
        echo_suppressed: usize,
        clamped_to_in_review: usize,
        conflicts: Vec<SyncConflict>,
    },
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct BaseSnapshot {
    title: String,
    description: String,
    status: String,
    remote_body: String,
}

/// Process a signature-verified webhook event through:
/// 1. Idempotent `webhook_deliveries` deduplication (`Duplicate` returns with 0 writes).
/// 2. Strict [`evaluate_inbound_trust`] boundary (`OutboundOnly` drops, untrusted -> `sync_quarantine`).
/// 3. Echo suppression, 3-way conflict resolution, and Harness `Done -> InReview` safety clamp.
#[allow(clippy::too_many_arguments)]
pub fn process_verified_webhook<F>(
    sync_store: &SyncStore,
    storage: &dyn Storage,
    connector_id: &str,
    project_id: &ProjectId,
    trust_policy: InboundTrustPolicy,
    delivery_id: &str,
    parsed_event: ParsedWebhookEvent,
    has_unsatisfied_gates: F,
) -> SyncResult<WebhookOutcome>
where
    F: Fn(&TaskId) -> bool,
{
    if delivery_id.trim().is_empty() {
        return Err(SyncError::Validation(
            "webhook delivery_id is required".into(),
        ));
    }

    // 1. Idempotent deduplication check BEFORE any state mutation.
    let newly_recorded =
        sync_store.record_webhook_delivery(connector_id, delivery_id, &parsed_event.event_kind)?;
    if !newly_recorded {
        tracing::debug!(
            connector_id,
            project_id = %project_id.0,
            delivery_id,
            event_kind = %parsed_event.event_kind,
            "duplicate webhook delivery ignored"
        );
        return Ok(WebhookOutcome::Duplicate {
            delivery_id: delivery_id.to_string(),
        });
    }

    let mut tasks_created = 0usize;
    let mut tasks_updated = 0usize;
    let mut comments_ingested = 0usize;
    let mut quarantined = 0usize;
    let mut dropped_outbound_only = 0usize;
    let mut echo_suppressed = 0usize;
    let mut clamped_to_in_review = 0usize;
    let mut conflicts = Vec::new();

    // 2. Process issues through strict trust gate.
    for issue in parsed_event.issues {
        match evaluate_inbound_trust(trust_policy, project_id, &issue.author, storage)? {
            TrustDecision::DropOutboundOnly => {
                dropped_outbound_only += 1;
                continue;
            }
            TrustDecision::Quarantine { reason } => {
                tracing::warn!(
                    connector_id,
                    project_id = %project_id.0,
                    delivery_id,
                    external_id = %issue.external_id,
                    payload_kind = "issue",
                    reason = %reason,
                    "webhook issue quarantined"
                );
                sync_store.insert_quarantine(InsertQuarantineInput {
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
                quarantined += 1;
                continue;
            }
            TrustDecision::Allow { principal_id } => {
                let effective_actor = resolve_actor(storage, project_id, principal_id)?;
                let remote_hash = content_hash(&[&issue.title, &issue.body, issue.state.as_str()]);

                if let Some(link) =
                    sync_store.get_link_by_external(connector_id, &issue.external_id)?
                {
                    if link.last_content_hash == remote_hash {
                        echo_suppressed += 1;
                        continue;
                    }
                    let task_id = TaskId::from(link.entity_id.clone());
                    let task = storage.get_task(&task_id)?;
                    let base: BaseSnapshot =
                        serde_json::from_value(link.base_snapshot_json.clone()).unwrap_or_default();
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
                        ConflictPreference::PreferRemote,
                    );
                    let desc_res = resolve_three_way(
                        "description",
                        ThreeWayScalar {
                            base: base.description.clone(),
                            local: task.description.clone(),
                            remote: remote_desc.clone(),
                        },
                        ConflictPreference::PreferRemote,
                    );
                    let status_res = resolve_three_way(
                        "status",
                        ThreeWayScalar {
                            base: base_status,
                            local: task.status,
                            remote: remote_status,
                        },
                        ConflictPreference::PreferRemote,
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

                    let (final_status, was_clamped) =
                        clamp_remote_status(resolved_status, has_unsatisfied_gates(&task.id));
                    if was_clamped {
                        tracing::warn!(
                            connector_id,
                            project_id = %project_id.0,
                            delivery_id,
                            task_id = %task.id.0,
                            "webhook harness safety clamp held remote Done at InReview"
                        );
                        clamped_to_in_review += 1;
                    }

                    let mut cur_task = task;
                    if new_title != cur_task.title || new_desc != cur_task.description {
                        cur_task = storage.update_task(
                            &effective_actor,
                            &cur_task.id,
                            UpdateTaskPatch {
                                title: Some(new_title),
                                description: Some(new_desc),
                                ..UpdateTaskPatch::default()
                            },
                            cur_task.version,
                        )?;
                    }

                    if final_status != cur_task.status {
                        cur_task = apply_status_transition(
                            storage,
                            &effective_actor,
                            &cur_task,
                            final_status,
                            was_clamped,
                        )?;
                    }

                    if !task_conflicts.is_empty() {
                        let conflict_fields: Vec<&str> =
                            task_conflicts.iter().map(|c| c.field.as_str()).collect();
                        tracing::warn!(
                            connector_id,
                            project_id = %project_id.0,
                            delivery_id,
                            task_id = %cur_task.id.0,
                            conflict_count = task_conflicts.len(),
                            fields = ?conflict_fields,
                            "webhook 3-way conflict detected"
                        );
                        let thread = storage.ensure_entity_thread(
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
                        storage.post_message(
                            &effective_actor,
                            PostMessageInput {
                                project_id: project_id.clone(),
                                thread_id: thread.id,
                                body: format!(
                                    "[SyncConflict] Detected 3-way webhook conflict:\n{summary}"
                                ),
                                mentions: vec![],
                                reply_to_message_id: None,
                                on_behalf_of_principal_id: None,
                            },
                        )?;
                        conflicts.extend(task_conflicts);
                    }

                    let new_snapshot = BaseSnapshot {
                        title: cur_task.title.clone(),
                        description: cur_task.description.clone(),
                        status: cur_task.status.as_str().to_string(),
                        remote_body: issue.body.clone(),
                    };
                    sync_store.upsert_external_link(UpsertExternalLinkInput {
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
                    tasks_updated += 1;
                } else {
                    let clean_desc = strip_managed_block(&issue.body);
                    let mut task = storage.create_task(
                        &effective_actor,
                        CreateTaskInput {
                            project_id: project_id.clone(),
                            epic_id: None,
                            milestone_id: None,
                            title: issue.title.clone(),
                            description: clean_desc,
                            priority: 2,
                            size: TaskSize::M,
                            area_tags: issue.labels.clone(),
                            assignee_principal_id: None,
                        },
                    )?;

                    if issue.state == ExternalIssueState::Closed {
                        let (final_status, was_clamped) =
                            clamp_remote_status(TaskStatus::Done, has_unsatisfied_gates(&task.id));
                        if was_clamped {
                            clamped_to_in_review += 1;
                        }
                        task = apply_status_transition(
                            storage,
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
                    sync_store.upsert_external_link(UpsertExternalLinkInput {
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
                    tasks_created += 1;
                }
            }
        }
    }

    // 3. Process comments through strict trust gate.
    for comment in parsed_event.comments {
        match evaluate_inbound_trust(trust_policy, project_id, &comment.author, storage)? {
            TrustDecision::DropOutboundOnly => {
                dropped_outbound_only += 1;
                continue;
            }
            TrustDecision::Quarantine { reason } => {
                tracing::warn!(
                    connector_id,
                    project_id = %project_id.0,
                    delivery_id,
                    external_id = %comment.external_id,
                    payload_kind = "comment",
                    reason = %reason,
                    "webhook comment quarantined"
                );
                let linked_task_id = sync_store
                    .get_link_by_external(connector_id, &comment.issue_external_id)?
                    .map(|l| l.entity_id);
                sync_store.insert_quarantine(InsertQuarantineInput {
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
                quarantined += 1;
                continue;
            }
            TrustDecision::Allow { principal_id } => {
                if extract_estado_message_id(&comment.body).is_some() {
                    echo_suppressed += 1;
                    continue;
                }
                if sync_store
                    .get_link_by_external(connector_id, &comment.external_id)?
                    .is_some()
                {
                    echo_suppressed += 1;
                    continue;
                }
                let Some(task_link) =
                    sync_store.get_link_by_external(connector_id, &comment.issue_external_id)?
                else {
                    continue;
                };

                let effective_actor = resolve_actor(storage, project_id, principal_id)?;
                let thread = storage.ensure_entity_thread(
                    &effective_actor,
                    project_id,
                    EntityKind::Task,
                    &task_link.entity_id,
                )?;
                let msg = storage.post_message(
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
                sync_store.upsert_external_link(UpsertExternalLinkInput {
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
                comments_ingested += 1;
            }
        }
    }

    tracing::info!(
        connector_id,
        project_id = %project_id.0,
        delivery_id,
        event_kind = %parsed_event.event_kind,
        tasks_created,
        tasks_updated,
        comments_ingested,
        quarantined,
        conflicts = conflicts.len(),
        clamped = clamped_to_in_review,
        echo_suppressed,
        dropped_outbound_only,
        "processed verified webhook"
    );

    Ok(WebhookOutcome::Processed {
        delivery_id: delivery_id.to_string(),
        event_kind: parsed_event.event_kind,
        tasks_created,
        tasks_updated,
        comments_ingested,
        quarantined,
        dropped_outbound_only,
        echo_suppressed,
        clamped_to_in_review,
        conflicts,
    })
}

fn resolve_actor(
    storage: &dyn Storage,
    project_id: &ProjectId,
    principal_id: Option<PrincipalId>,
) -> SyncResult<ActorContext> {
    if let Some(pid) = principal_id {
        return Ok(ActorContext::human(pid));
    }
    let members = storage.list_memberships(project_id)?;
    let fallback = members
        .into_iter()
        .max_by_key(|m| m.role.rank())
        .map(|m| m.principal_id)
        .ok_or_else(|| {
            SyncError::Validation(format!(
                "project {} has no member principal to attribute collaborator webhook",
                project_id.0
            ))
        })?;
    Ok(ActorContext::human(fallback))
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

fn apply_status_transition(
    storage: &dyn Storage,
    actor: &ActorContext,
    task: &Task,
    target: TaskStatus,
    was_clamped: bool,
) -> SyncResult<Task> {
    match target {
        TaskStatus::Done => Ok(storage.complete_task(
            actor,
            &task.id,
            Some("Synced Done from external webhook".into()),
            true,
        )?),
        TaskStatus::InReview => Ok(storage.transition_task(
            actor,
            &task.id,
            TaskTransition::EnterReview {
                msg: Some(if was_clamped {
                    "Remote Done clamped to InReview (unsatisfied harness gates)".into()
                } else {
                    "Synced InReview from external webhook".into()
                }),
            },
            None,
        )?),
        TaskStatus::InProgress => {
            if task.status.is_terminal() {
                let reopened =
                    storage.transition_task(actor, &task.id, TaskTransition::Reopen, None)?;
                Ok(storage.transition_task(actor, &reopened.id, TaskTransition::Start, None)?)
            } else if task.status == TaskStatus::Defined {
                Ok(storage.transition_task(actor, &task.id, TaskTransition::Start, None)?)
            } else {
                Ok(storage.transition_task(
                    actor,
                    &task.id,
                    TaskTransition::Resume {
                        msg: Some("Reopened from external webhook".into()),
                    },
                    None,
                )?)
            }
        }
        TaskStatus::Cancelled => Ok(storage.transition_task(
            actor,
            &task.id,
            TaskTransition::Cancel {
                reason: "Cancelled from external webhook".into(),
            },
            None,
        )?),
        TaskStatus::Defined => {
            if task.status.is_terminal() {
                Ok(storage.transition_task(actor, &task.id, TaskTransition::Reopen, None)?)
            } else {
                Ok(task.clone())
            }
        }
        _ => Ok(task.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_and_linear_hmac_verification_is_strict() {
        let secret = "whsec_super_secret_key_123";
        let body = br#"{"action":"opened","issue":{"id":1}}"#;
        let hex = compute_hmac_sha256_hex(secret, body);
        let gh_sig = format!("sha256={hex}");

        assert!(verify_github_signature(secret, body, &gh_sig));
        assert!(verify_linear_signature(secret, body, &hex));

        // Missing prefix / wrong secret / tampered body / empty secret must all fail
        assert!(!verify_github_signature(secret, body, &hex));
        assert!(!verify_github_signature("wrong", body, &gh_sig));
        assert!(!verify_github_signature(secret, b"tampered", &gh_sig));
        assert!(!verify_github_signature("", body, &gh_sig));

        assert!(!verify_linear_signature(secret, body, &gh_sig));
        assert!(!verify_linear_signature("wrong", body, &hex));
        assert!(!verify_linear_signature(secret, b"tampered", &hex));
        assert!(!verify_linear_signature("", body, &hex));
    }

    #[test]
    fn parses_github_and_linear_webhook_payloads() {
        let gh_body = serde_json::to_vec(&json!({
            "action": "edited",
            "sender": { "id": 999, "login": "evil-editor" },
            "issue": {
                "id": 1001,
                "node_id": "I_kwDO1",
                "number": 7,
                "html_url": "https://github.com/org/repo/issues/7",
                "title": "Fix auth",
                "body": "Details",
                "state": "open",
                "author_association": "MEMBER",
                "user": { "id": 42, "login": "maya" },
                "labels": [{ "name": "security" }]
            }
        }))
        .unwrap();
        let parsed = parse_github_webhook("del_1", "issues", &gh_body).unwrap();
        assert_eq!(parsed.issues.len(), 1);
        assert_eq!(parsed.issues[0].author.external_user_id, "42");
        assert_eq!(
            parsed.issues[0].author.editor_external_user_id.as_deref(),
            Some("999")
        );

        let lin_body = serde_json::to_vec(&json!({
            "action": "create",
            "type": "Comment",
            "actor": { "id": "lin_usr_42", "name": "Maya" },
            "url": "https://linear.app/estado/comment/c1",
            "webhookTimestamp": 1700000000000i64,
            "data": {
                "id": "lin_cmt_1",
                "issueId": "lin_iss_1",
                "body": "Looks great!",
                "userId": "lin_usr_42"
            }
        }))
        .unwrap();
        let parsed_lin = parse_linear_webhook("del_2", &lin_body).unwrap();
        assert_eq!(parsed_lin.comments.len(), 1);
        assert_eq!(parsed_lin.comments[0].author.provider, "linear");
        assert_eq!(parsed_lin.comments[0].author.external_user_id, "lin_usr_42");
        assert_eq!(parsed_lin.comments[0].issue_external_id, "lin_iss_1");
    }
}
