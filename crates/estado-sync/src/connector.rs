//! External tracker DTOs and the async `SyncConnector` trait.

use crate::error::SyncResult;
use crate::redactor::RedactionReport;
use crate::store::SyncProvider;
use crate::trust::InboundAuthor;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::pin::Pin;

/// Object-safe boxed `Send` future alias used by async sync traits.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalIssueState {
    Open,
    Closed,
}

impl ExternalIssueState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalIssue {
    pub external_id: String,
    pub external_number: Option<u64>,
    pub external_url: String,
    pub title: String,
    pub body: String,
    pub state: ExternalIssueState,
    pub labels: Vec<String>,
    pub parent_external_number: Option<u64>,
    pub author: InboundAuthor,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalComment {
    pub external_id: String,
    pub issue_external_id: String,
    pub external_url: String,
    pub body: String,
    pub author: InboundAuthor,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalPullRequest {
    pub external_id: String,
    pub number: u64,
    pub url: String,
    pub title: String,
    pub head_branch: String,
    pub base_branch: String,
    pub draft: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PushIssueRequest {
    pub existing_external_id: Option<String>,
    pub existing_external_number: Option<u64>,
    pub parent_external_number: Option<u64>,
    pub title: String,
    pub body: String,
    pub state: ExternalIssueState,
    pub labels: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushIssueOutcome {
    pub external_id: String,
    pub external_number: Option<u64>,
    pub external_url: String,
    pub redaction: RedactionReport,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PushCommentRequest {
    pub issue_external_id: String,
    pub issue_external_number: Option<u64>,
    pub body: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushCommentOutcome {
    pub external_id: String,
    pub external_url: String,
    pub redaction: RedactionReport,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullBatch {
    pub issues: Vec<ExternalIssue>,
    pub comments: Vec<ExternalComment>,
    pub next_cursor: Option<String>,
    pub next_etag: Option<String>,
    pub not_modified: bool,
}

/// Provider-agnostic bidirectional tracker connector trait.
/// Outbound writes in [`crate::engine::SyncEngine`] are always wrapped in [`crate::redactor::RedactingConnector`].
pub trait SyncConnector: Send + Sync {
    fn provider(&self) -> SyncProvider;

    fn push_issue<'a>(
        &'a self,
        req: PushIssueRequest,
    ) -> BoxFuture<'a, SyncResult<PushIssueOutcome>>;

    fn push_comment<'a>(
        &'a self,
        req: PushCommentRequest,
    ) -> BoxFuture<'a, SyncResult<PushCommentOutcome>>;

    fn pull_updates<'a>(
        &'a self,
        cursor: Option<&'a str>,
        etag: Option<&'a str>,
    ) -> BoxFuture<'a, SyncResult<PullBatch>>;
}

impl<C: SyncConnector + ?Sized> SyncConnector for &C {
    fn provider(&self) -> SyncProvider {
        (**self).provider()
    }

    fn push_issue<'a>(
        &'a self,
        req: PushIssueRequest,
    ) -> BoxFuture<'a, SyncResult<PushIssueOutcome>> {
        (**self).push_issue(req)
    }

    fn push_comment<'a>(
        &'a self,
        req: PushCommentRequest,
    ) -> BoxFuture<'a, SyncResult<PushCommentOutcome>> {
        (**self).push_comment(req)
    }

    fn pull_updates<'a>(
        &'a self,
        cursor: Option<&'a str>,
        etag: Option<&'a str>,
    ) -> BoxFuture<'a, SyncResult<PullBatch>> {
        (**self).pull_updates(cursor, etag)
    }
}
