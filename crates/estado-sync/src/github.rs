//! GitHub Issues, GA Sub-issues, Comments, GraphQL `userContentEdits`, and Draft PR Connector.
//!
//! Uses a pluggable async [`GitHubTransport`] trait so the full REST + GraphQL protocol
//! (including `ETag` `304 Not Modified` zero-quota polling and actual-editor verification)
//! is 100% deterministically testable via [`MockGitHubTransport`].

use crate::connector::{
    BoxFuture, ExternalComment, ExternalIssue, ExternalIssueState, ExternalPullRequest, PullBatch,
    PushCommentOutcome, PushCommentRequest, PushIssueOutcome, PushIssueRequest, SyncConnector,
};
use crate::error::{SyncError, SyncResult};
use crate::redactor::redact_secrets;
use crate::store::SyncProvider;
use crate::trust::InboundAuthor;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Minimal HTTP response returned by [`GitHubTransport`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpResponse {
    pub status: u16,
    pub etag: Option<String>,
    pub body: Value,
}

/// Pluggable async GitHub REST + GraphQL transport.
pub trait GitHubTransport: Send + Sync {
    fn rest_get_with_etag<'a>(
        &'a self,
        path: &'a str,
        etag: Option<&'a str>,
    ) -> BoxFuture<'a, SyncResult<HttpResponse>>;

    fn rest_post<'a>(
        &'a self,
        path: &'a str,
        body: Value,
    ) -> BoxFuture<'a, SyncResult<HttpResponse>>;

    fn rest_patch<'a>(
        &'a self,
        path: &'a str,
        body: Value,
    ) -> BoxFuture<'a, SyncResult<HttpResponse>>;

    fn graphql_query<'a>(
        &'a self,
        query: &'a str,
        variables: Value,
    ) -> BoxFuture<'a, SyncResult<Value>>;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubConfig {
    pub owner: String,
    pub repo: String,
    pub default_branch: String,
}

impl GitHubConfig {
    pub fn new(owner: impl Into<String>, repo: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            repo: repo.into(),
            default_branch: "main".into(),
        }
    }
}

const USER_CONTENT_EDITS_QUERY: &str = r#"
query($owner: String!, $repo: String!, $number: Int!) {
  repository(owner: $owner, name: $repo) {
    issue(number: $number) {
      userContentEdits(last: 1) {
        nodes {
          editor {
            ... on User {
              databaseId
              login
            }
          }
        }
      }
    }
  }
}
"#;

/// GitHub bidirectional connector supporting REST issues, GA Sub-issues, ETag 304 polling,
/// GraphQL `userContentEdits` actual-editor extraction, and Draft PR creation.
pub struct GitHubConnector<T: GitHubTransport> {
    config: GitHubConfig,
    transport: T,
}

impl<T: GitHubTransport> GitHubConnector<T> {
    pub fn new(config: GitHubConfig, transport: T) -> Self {
        Self { config, transport }
    }

    pub fn config(&self) -> &GitHubConfig {
        &self.config
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Create a Draft Pull Request on GitHub (redacting title & body defensively before sending).
    pub async fn create_draft_pr(
        &self,
        title: &str,
        body: &str,
        head_branch: &str,
        base_branch: Option<&str>,
    ) -> SyncResult<ExternalPullRequest> {
        let (clean_title, _) = redact_secrets(title);
        let (clean_body, _) = redact_secrets(body);
        let base = base_branch.unwrap_or(&self.config.default_branch);
        let path = format!("/repos/{}/{}/pulls", self.config.owner, self.config.repo);
        let resp = self
            .transport
            .rest_post(
                &path,
                json!({
                    "title": clean_title,
                    "body": clean_body,
                    "head": head_branch,
                    "base": base,
                    "draft": true,
                }),
            )
            .await?;

        if !(200..300).contains(&resp.status) {
            tracing::warn!(
                owner = %self.config.owner,
                repo = %self.config.repo,
                status = resp.status,
                "GitHub create_draft_pr request failed"
            );
            return Err(SyncError::Connector(format!(
                "GitHub create_draft_pr failed with HTTP {}: {}",
                resp.status, resp.body
            )));
        }

        let number = resp
            .body
            .get("number")
            .and_then(Value::as_u64)
            .ok_or_else(|| SyncError::Connector("missing PR number in GitHub response".into()))?;
        let external_id = extract_id_string(&resp.body, "node_id")
            .or_else(|| extract_id_string(&resp.body, "id"))
            .unwrap_or_else(|| format!("gh_pr_{number}"));
        let url = resp
            .body
            .get("html_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        Ok(ExternalPullRequest {
            external_id,
            number,
            url,
            title: clean_title,
            head_branch: head_branch.to_string(),
            base_branch: base.to_string(),
            draft: resp
                .body
                .get("draft")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        })
    }

    async fn fetch_last_editor_user_id(&self, issue_number: u64) -> SyncResult<Option<String>> {
        let gql = self
            .transport
            .graphql_query(
                USER_CONTENT_EDITS_QUERY,
                json!({
                    "owner": self.config.owner,
                    "repo": self.config.repo,
                    "number": issue_number,
                }),
            )
            .await?;
        let editor_id = gql
            .pointer("/data/repository/issue/userContentEdits/nodes/0/editor/databaseId")
            .and_then(|v| {
                v.as_u64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(str::to_string))
            });
        Ok(editor_id)
    }
}

impl<T: GitHubTransport> SyncConnector for GitHubConnector<T> {
    fn provider(&self) -> SyncProvider {
        SyncProvider::Github
    }

    fn push_issue<'a>(
        &'a self,
        req: PushIssueRequest,
    ) -> BoxFuture<'a, SyncResult<PushIssueOutcome>> {
        Box::pin(async move {
            let (resp, is_create) = if let Some(num) = req.existing_external_number {
                let path = format!(
                    "/repos/{}/{}/issues/{num}",
                    self.config.owner, self.config.repo
                );
                let resp = self
                    .transport
                    .rest_patch(
                        &path,
                        json!({
                            "title": req.title,
                            "body": req.body,
                            "state": req.state.as_str(),
                            "labels": req.labels,
                        }),
                    )
                    .await?;
                (resp, false)
            } else {
                let path = format!("/repos/{}/{}/issues", self.config.owner, self.config.repo);
                let resp = self
                    .transport
                    .rest_post(
                        &path,
                        json!({
                            "title": req.title,
                            "body": req.body,
                            "labels": req.labels,
                        }),
                    )
                    .await?;
                (resp, true)
            };

            if !(200..300).contains(&resp.status) {
                tracing::warn!(
                    owner = %self.config.owner,
                    repo = %self.config.repo,
                    is_create,
                    status = resp.status,
                    "GitHub push_issue request failed"
                );
                return Err(SyncError::Connector(format!(
                    "GitHub push_issue failed with HTTP {}: {}",
                    resp.status, resp.body
                )));
            }

            let number = resp.body.get("number").and_then(Value::as_u64);
            let numeric_id = resp.body.get("id").and_then(Value::as_u64);
            let external_id = extract_id_string(&resp.body, "node_id")
                .or_else(|| extract_id_string(&resp.body, "id"))
                .ok_or_else(|| {
                    SyncError::Connector("missing issue id/node_id in GitHub response".into())
                })?;
            let external_url = resp
                .body
                .get("html_url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();

            // Link newly created subtask via GitHub GA Sub-issues endpoint if parent exists.
            if is_create
                && let (Some(parent_num), Some(child_id)) = (req.parent_external_number, numeric_id)
            {
                let sub_path = format!(
                    "/repos/{}/{}/issues/{parent_num}/sub_issues",
                    self.config.owner, self.config.repo
                );
                let sub_resp = self
                    .transport
                    .rest_post(&sub_path, json!({ "sub_issue_id": child_id }))
                    .await?;
                if !(200..300).contains(&sub_resp.status) {
                    return Err(SyncError::Connector(format!(
                        "GitHub GA sub_issues attach failed with HTTP {}: {}",
                        sub_resp.status, sub_resp.body
                    )));
                }
            }

            Ok(PushIssueOutcome {
                external_id,
                external_number: number,
                external_url,
                redaction: Default::default(),
            })
        })
    }

    fn push_comment<'a>(
        &'a self,
        req: PushCommentRequest,
    ) -> BoxFuture<'a, SyncResult<PushCommentOutcome>> {
        Box::pin(async move {
            let num = req.issue_external_number.ok_or_else(|| {
                SyncError::Validation("GitHub push_comment requires issue_external_number".into())
            })?;
            let path = format!(
                "/repos/{}/{}/issues/{num}/comments",
                self.config.owner, self.config.repo
            );
            let resp = self
                .transport
                .rest_post(&path, json!({ "body": req.body }))
                .await?;
            if !(200..300).contains(&resp.status) {
                return Err(SyncError::Connector(format!(
                    "GitHub push_comment failed with HTTP {}: {}",
                    resp.status, resp.body
                )));
            }
            let external_id = extract_id_string(&resp.body, "node_id")
                .or_else(|| extract_id_string(&resp.body, "id"))
                .ok_or_else(|| {
                    SyncError::Connector("missing comment id in GitHub response".into())
                })?;
            let external_url = resp
                .body
                .get("html_url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            Ok(PushCommentOutcome {
                external_id,
                external_url,
                redaction: Default::default(),
            })
        })
    }

    fn pull_updates<'a>(
        &'a self,
        cursor: Option<&'a str>,
        etag: Option<&'a str>,
    ) -> BoxFuture<'a, SyncResult<PullBatch>> {
        Box::pin(async move {
            let mut issues_path = format!(
                "/repos/{}/{}/issues?state=all&sort=updated&direction=asc",
                self.config.owner, self.config.repo
            );
            if let Some(since) = cursor {
                issues_path.push_str(&format!("&since={since}"));
            }

            let issues_resp = self
                .transport
                .rest_get_with_etag(&issues_path, etag)
                .await?;

            // 304 Not Modified -> zero quota cost, zero writes!
            if issues_resp.status == 304 {
                return Ok(PullBatch {
                    issues: vec![],
                    comments: vec![],
                    next_cursor: cursor.map(str::to_string),
                    next_etag: etag.map(str::to_string),
                    not_modified: true,
                });
            }

            if !(200..300).contains(&issues_resp.status) {
                return Err(SyncError::Connector(format!(
                    "GitHub pull issues failed with HTTP {}: {}",
                    issues_resp.status, issues_resp.body
                )));
            }

            let raw_issues = issues_resp.body.as_array().cloned().unwrap_or_default();
            let mut issues = Vec::new();
            let mut max_updated_str: Option<String> = cursor.map(str::to_string);

            for item in raw_issues {
                // Skip pull requests returned on the `/issues` REST endpoint.
                if item.get("pull_request").is_some() {
                    continue;
                }
                let number = item.get("number").and_then(Value::as_u64);
                let external_id = extract_id_string(&item, "node_id")
                    .or_else(|| extract_id_string(&item, "id"))
                    .unwrap_or_default();
                let external_url = item
                    .get("html_url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let title = item
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let body = item
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let state = match item.get("state").and_then(Value::as_str) {
                    Some("closed") => ExternalIssueState::Closed,
                    _ => ExternalIssueState::Open,
                };
                let labels = item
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

                let author_uid = item
                    .pointer("/user/id")
                    .and_then(|v| {
                        v.as_u64()
                            .map(|n| n.to_string())
                            .or_else(|| v.as_str().map(str::to_string))
                    })
                    .unwrap_or_default();
                let author_handle = item
                    .pointer("/user/login")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let is_collab = is_collaborator_association(
                    item.get("author_association").and_then(Value::as_str),
                );

                // Query GraphQL `userContentEdits` to obtain the ACTUAL last editor's immutable user ID.
                let editor_external_user_id = if let Some(num) = number {
                    self.fetch_last_editor_user_id(num).await?
                } else {
                    None
                };

                if let Some(updated_s) = item.get("updated_at").and_then(Value::as_str) {
                    max_updated_str = Some(updated_s.to_string());
                }

                issues.push(ExternalIssue {
                    external_id,
                    external_number: number,
                    external_url,
                    title,
                    body,
                    state,
                    labels,
                    parent_external_number: item.get("parent_issue_number").and_then(Value::as_u64),
                    author: InboundAuthor {
                        provider: "github".into(),
                        external_user_id: author_uid,
                        external_handle: author_handle,
                        editor_external_user_id,
                        is_repo_collaborator: is_collab,
                    },
                    updated_at_ms: item
                        .get("updated_at_ms")
                        .and_then(Value::as_i64)
                        .unwrap_or(0),
                });
            }

            // Fetch comments stream
            let mut comments_path = format!(
                "/repos/{}/{}/issues/comments",
                self.config.owner, self.config.repo
            );
            if let Some(since) = cursor {
                comments_path.push_str(&format!("?since={since}"));
            }
            let comments_resp = self
                .transport
                .rest_get_with_etag(&comments_path, None)
                .await?;
            let mut comments = Vec::new();
            if (200..300).contains(&comments_resp.status) {
                for c in comments_resp.body.as_array().cloned().unwrap_or_default() {
                    let external_id = extract_id_string(&c, "node_id")
                        .or_else(|| extract_id_string(&c, "id"))
                        .unwrap_or_default();
                    let issue_external_id = c
                        .get("issue_external_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .unwrap_or_default();
                    let external_url = c
                        .get("html_url")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let body = c
                        .get("body")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let author_uid = c
                        .pointer("/user/id")
                        .and_then(|v| {
                            v.as_u64()
                                .map(|n| n.to_string())
                                .or_else(|| v.as_str().map(str::to_string))
                        })
                        .unwrap_or_default();
                    let author_handle = c
                        .pointer("/user/login")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    let is_collab = is_collaborator_association(
                        c.get("author_association").and_then(Value::as_str),
                    );
                    comments.push(ExternalComment {
                        external_id,
                        issue_external_id,
                        external_url,
                        body,
                        author: InboundAuthor {
                            provider: "github".into(),
                            external_user_id: author_uid,
                            external_handle: author_handle,
                            editor_external_user_id: None,
                            is_repo_collaborator: is_collab,
                        },
                        created_at_ms: c.get("created_at_ms").and_then(Value::as_i64).unwrap_or(0),
                        updated_at_ms: c.get("updated_at_ms").and_then(Value::as_i64).unwrap_or(0),
                    });
                }
            }

            Ok(PullBatch {
                issues,
                comments,
                next_cursor: max_updated_str,
                next_etag: issues_resp.etag,
                not_modified: false,
            })
        })
    }
}

fn extract_id_string(v: &Value, key: &str) -> Option<String> {
    let field = v.get(key)?;
    if let Some(s) = field.as_str() {
        Some(s.to_string())
    } else {
        field.as_u64().map(|n| n.to_string())
    }
}

fn is_collaborator_association(assoc: Option<&str>) -> bool {
    matches!(assoc, Some("OWNER" | "MEMBER" | "COLLABORATOR"))
}

// ---------------------------------------------------------------------------
// MockGitHubTransport for deterministic end-to-end tests
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct MockGitHubIssue {
    pub id: u64,
    pub node_id: String,
    pub number: u64,
    pub title: String,
    pub body: String,
    pub state: String,
    pub labels: Vec<String>,
    pub author_id: u64,
    pub author_login: String,
    pub author_association: String,
    pub last_editor_id: Option<u64>,
    pub updated_at: String,
}

#[derive(Clone, Debug)]
pub struct MockGitHubComment {
    pub id: u64,
    pub node_id: String,
    pub issue_external_id: String,
    pub issue_number: u64,
    pub body: String,
    pub author_id: u64,
    pub author_login: String,
    pub author_association: String,
}

#[derive(Clone, Debug)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    pub body: Value,
}

#[derive(Default)]
struct MockState {
    next_id: u64,
    next_number: u64,
    etag_version: u64,
    issues: Vec<MockGitHubIssue>,
    comments: Vec<MockGitHubComment>,
    sub_issue_links: Vec<(u64, u64)>, // (parent_number, child_numeric_id)
    pull_requests: Vec<ExternalPullRequest>,
    requests: Vec<RecordedRequest>,
    default_author_id: u64,
    default_author_login: String,
    editors_by_number: HashMap<u64, u64>,
}

/// Rich in-memory GitHub REST + GraphQL mock transport supporting ETag `304 Not Modified`,
/// GA Sub-issues, GraphQL `userContentEdits`, comments, and Draft PR creation.
#[derive(Clone)]
pub struct MockGitHubTransport {
    owner: String,
    repo: String,
    state: Arc<Mutex<MockState>>,
}

impl MockGitHubTransport {
    pub fn new(owner: impl Into<String>, repo: impl Into<String>) -> Self {
        Self {
            owner: owner.into(),
            repo: repo.into(),
            state: Arc::new(Mutex::new(MockState {
                next_id: 1000,
                next_number: 1,
                etag_version: 1,
                default_author_id: 42,
                default_author_login: "maya".into(),
                ..MockState::default()
            })),
        }
    }

    pub fn set_default_author(&self, user_id: u64, login: impl Into<String>) {
        let mut st = self.state.lock().unwrap();
        st.default_author_id = user_id;
        st.default_author_login = login.into();
    }

    pub fn seed_issue(&self, issue: MockGitHubIssue) {
        let mut st = self.state.lock().unwrap();
        st.next_number = st.next_number.max(issue.number + 1);
        st.next_id = st.next_id.max(issue.id + 1);
        if let Some(ed) = issue.last_editor_id {
            st.editors_by_number.insert(issue.number, ed);
        }
        st.issues.push(issue);
        st.etag_version += 1;
    }

    pub fn seed_comment(&self, comment: MockGitHubComment) {
        let mut st = self.state.lock().unwrap();
        st.next_id = st.next_id.max(comment.id + 1);
        st.comments.push(comment);
        st.etag_version += 1;
    }

    /// Mutate an existing mock issue as a specified remote user (simulating remote edits & `userContentEdits`).
    pub fn edit_issue_remotely(
        &self,
        number: u64,
        editor_id: u64,
        new_title: Option<&str>,
        new_body: Option<&str>,
        new_state: Option<&str>,
    ) {
        let mut st = self.state.lock().unwrap();
        if let Some(iss) = st.issues.iter_mut().find(|i| i.number == number) {
            if let Some(t) = new_title {
                iss.title = t.to_string();
            }
            if let Some(b) = new_body {
                iss.body = b.to_string();
            }
            if let Some(s) = new_state {
                iss.state = s.to_string();
            }
            iss.last_editor_id = Some(editor_id);
        }
        st.editors_by_number.insert(number, editor_id);
        st.etag_version += 1;
    }

    pub fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.state.lock().unwrap().requests.clone()
    }

    pub fn sub_issue_links(&self) -> Vec<(u64, u64)> {
        self.state.lock().unwrap().sub_issue_links.clone()
    }

    pub fn issues_snapshot(&self) -> Vec<MockGitHubIssue> {
        self.state.lock().unwrap().issues.clone()
    }

    pub fn pull_requests_snapshot(&self) -> Vec<ExternalPullRequest> {
        self.state.lock().unwrap().pull_requests.clone()
    }

    pub fn current_etag(&self) -> String {
        let st = self.state.lock().unwrap();
        format!("W/\"etag-{}\"", st.etag_version)
    }
}

impl GitHubTransport for MockGitHubTransport {
    fn rest_get_with_etag<'a>(
        &'a self,
        path: &'a str,
        etag: Option<&'a str>,
    ) -> BoxFuture<'a, SyncResult<HttpResponse>> {
        Box::pin(async move {
            let mut st = self.state.lock().unwrap();
            st.requests.push(RecordedRequest {
                method: "GET".into(),
                path: path.to_string(),
                body: json!({ "if_none_match": etag }),
            });

            let current_etag = format!("W/\"etag-{}\"", st.etag_version);

            if path.contains("/issues/comments") {
                let items: Vec<Value> = st
                    .comments
                    .iter()
                    .map(|c| {
                        json!({
                            "id": c.id,
                            "node_id": c.node_id,
                            "issue_external_id": c.issue_external_id,
                            "html_url": format!("https://github.com/{}/{}/issues/{}#issuecomment-{}", self.owner, self.repo, c.issue_number, c.id),
                            "body": c.body,
                            "author_association": c.author_association,
                            "user": { "id": c.author_id, "login": c.author_login },
                        })
                    })
                    .collect();
                return Ok(HttpResponse {
                    status: 200,
                    etag: Some(current_etag),
                    body: Value::Array(items),
                });
            }

            if etag.is_some_and(|e| e == current_etag) {
                return Ok(HttpResponse {
                    status: 304,
                    etag: Some(current_etag),
                    body: Value::Null,
                });
            }

            let items: Vec<Value> = st
                .issues
                .iter()
                .map(|i| {
                    json!({
                        "id": i.id,
                        "node_id": i.node_id,
                        "number": i.number,
                        "html_url": format!("https://github.com/{}/{}/issues/{}", self.owner, self.repo, i.number),
                        "title": i.title,
                        "body": i.body,
                        "state": i.state,
                        "labels": i.labels.iter().map(|l| json!({"name": l})).collect::<Vec<_>>(),
                        "author_association": i.author_association,
                        "user": { "id": i.author_id, "login": i.author_login },
                        "updated_at": i.updated_at,
                    })
                })
                .collect();

            Ok(HttpResponse {
                status: 200,
                etag: Some(current_etag),
                body: Value::Array(items),
            })
        })
    }

    fn rest_post<'a>(
        &'a self,
        path: &'a str,
        body: Value,
    ) -> BoxFuture<'a, SyncResult<HttpResponse>> {
        Box::pin(async move {
            let mut st = self.state.lock().unwrap();
            st.requests.push(RecordedRequest {
                method: "POST".into(),
                path: path.to_string(),
                body: body.clone(),
            });

            // GA Sub-issues endpoint: /repos/{o}/{r}/issues/{parent_num}/sub_issues
            if path.ends_with("/sub_issues") {
                let parent_num: u64 = path
                    .trim_end_matches("/sub_issues")
                    .rsplit('/')
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let child_id = body
                    .get("sub_issue_id")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                st.sub_issue_links.push((parent_num, child_id));
                st.etag_version += 1;
                return Ok(HttpResponse {
                    status: 201,
                    etag: None,
                    body: json!({ "parent": parent_num, "sub_issue_id": child_id }),
                });
            }

            // Issue comments: /repos/{o}/{r}/issues/{num}/comments
            if path.ends_with("/comments") {
                let issue_num: u64 = path
                    .trim_end_matches("/comments")
                    .rsplit('/')
                    .next()
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let id = st.next_id;
                st.next_id += 1;
                let node_id = format!("IC_mock_{id}");
                let issue_ext_id = st
                    .issues
                    .iter()
                    .find(|i| i.number == issue_num)
                    .map(|i| i.node_id.clone())
                    .unwrap_or_default();
                let comment_body = body
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let author_id = st.default_author_id;
                let author_login = st.default_author_login.clone();
                st.comments.push(MockGitHubComment {
                    id,
                    node_id: node_id.clone(),
                    issue_external_id: issue_ext_id,
                    issue_number: issue_num,
                    body: comment_body,
                    author_id,
                    author_login,
                    author_association: "OWNER".into(),
                });
                st.etag_version += 1;
                return Ok(HttpResponse {
                    status: 201,
                    etag: None,
                    body: json!({
                        "id": id,
                        "node_id": node_id,
                        "html_url": format!("https://github.com/{}/{}/issues/{issue_num}#issuecomment-{id}", self.owner, self.repo),
                    }),
                });
            }

            // Draft PR creation: /repos/{o}/{r}/pulls
            if path.ends_with("/pulls") {
                let num = st.next_number;
                st.next_number += 1;
                let id = st.next_id;
                st.next_id += 1;
                let node_id = format!("PR_mock_{id}");
                let url = format!("https://github.com/{}/{}/pull/{num}", self.owner, self.repo);
                let pr = ExternalPullRequest {
                    external_id: node_id.clone(),
                    number: num,
                    url: url.clone(),
                    title: body
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    head_branch: body
                        .get("head")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    base_branch: body
                        .get("base")
                        .and_then(Value::as_str)
                        .unwrap_or("main")
                        .to_string(),
                    draft: body.get("draft").and_then(Value::as_bool).unwrap_or(true),
                };
                st.pull_requests.push(pr.clone());
                return Ok(HttpResponse {
                    status: 201,
                    etag: None,
                    body: json!({
                        "id": id,
                        "node_id": node_id,
                        "number": num,
                        "html_url": url,
                        "draft": pr.draft,
                    }),
                });
            }

            // Create issue: /repos/{o}/{r}/issues
            let id = st.next_id;
            st.next_id += 1;
            let num = st.next_number;
            st.next_number += 1;
            let node_id = format!("I_mock_{id}");
            let author_id = st.default_author_id;
            let author_login = st.default_author_login.clone();
            let labels = body
                .get("labels")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();

            st.issues.push(MockGitHubIssue {
                id,
                node_id: node_id.clone(),
                number: num,
                title: body
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                body: body
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                state: "open".into(),
                labels,
                author_id,
                author_login,
                author_association: "OWNER".into(),
                last_editor_id: Some(author_id),
                updated_at: "2026-12-15T16:50:00Z".into(),
            });
            st.editors_by_number.insert(num, author_id);
            st.etag_version += 1;

            Ok(HttpResponse {
                status: 201,
                etag: None,
                body: json!({
                    "id": id,
                    "node_id": node_id,
                    "number": num,
                    "html_url": format!("https://github.com/{}/{}/issues/{num}", self.owner, self.repo),
                }),
            })
        })
    }

    fn rest_patch<'a>(
        &'a self,
        path: &'a str,
        body: Value,
    ) -> BoxFuture<'a, SyncResult<HttpResponse>> {
        Box::pin(async move {
            let mut st = self.state.lock().unwrap();
            st.requests.push(RecordedRequest {
                method: "PATCH".into(),
                path: path.to_string(),
                body: body.clone(),
            });
            let num: u64 = path
                .rsplit('/')
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let default_author = st.default_author_id;
            let Some(iss) = st.issues.iter_mut().find(|i| i.number == num) else {
                return Ok(HttpResponse {
                    status: 404,
                    etag: None,
                    body: json!({ "message": "Not Found" }),
                });
            };
            if let Some(t) = body.get("title").and_then(Value::as_str) {
                iss.title = t.to_string();
            }
            if let Some(b) = body.get("body").and_then(Value::as_str) {
                iss.body = b.to_string();
            }
            if let Some(s) = body.get("state").and_then(Value::as_str) {
                iss.state = s.to_string();
            }
            iss.last_editor_id = Some(default_author);
            let id = iss.id;
            let node_id = iss.node_id.clone();
            st.editors_by_number.insert(num, default_author);
            st.etag_version += 1;

            Ok(HttpResponse {
                status: 200,
                etag: None,
                body: json!({
                    "id": id,
                    "node_id": node_id,
                    "number": num,
                    "html_url": format!("https://github.com/{}/{}/issues/{num}", self.owner, self.repo),
                }),
            })
        })
    }

    fn graphql_query<'a>(
        &'a self,
        query: &'a str,
        variables: Value,
    ) -> BoxFuture<'a, SyncResult<Value>> {
        Box::pin(async move {
            let mut st = self.state.lock().unwrap();
            st.requests.push(RecordedRequest {
                method: "GRAPHQL".into(),
                path: "/graphql".into(),
                body: json!({ "query": query, "variables": variables }),
            });
            let number = variables.get("number").and_then(Value::as_u64).unwrap_or(0);
            let nodes = if let Some(&editor_id) = st.editors_by_number.get(&number) {
                vec![json!({
                    "editor": {
                        "databaseId": editor_id,
                        "login": format!("user_{editor_id}")
                    }
                })]
            } else {
                vec![]
            };
            Ok(json!({
                "data": {
                    "repository": {
                        "issue": {
                            "userContentEdits": {
                                "nodes": nodes
                            }
                        }
                    }
                }
            }))
        })
    }
}
