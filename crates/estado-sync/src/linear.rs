//! Linear GraphQL Connector with Complexity Budget Throttling (Phase 5 / 83.1).
//!
//! Uses a pluggable async [`LinearTransport`] trait so GraphQL mutations/queries
//! (`issueCreate`, `issueUpdate`, `commentCreate`, `team.issues`) and complexity
//! budget throttling are 100% deterministically testable via [`MockLinearTransport`].

use crate::connector::{
    BoxFuture, ExternalComment, ExternalIssue, ExternalIssueState, PullBatch, PushCommentOutcome,
    PushCommentRequest, PushIssueOutcome, PushIssueRequest, SyncConnector,
};
use crate::error::{SyncError, SyncResult};
use crate::store::SyncProvider;
use crate::trust::InboundAuthor;
use estado_core::clock::now_ms;
use estado_core::domain::TaskStatus;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Linear's standard GraphQL hourly complexity quota (250,000 points/hour).
pub const LINEAR_HOURLY_COMPLEXITY_QUOTA: u32 = 250_000;

/// Default safety reserve below which [`ComplexityBudget`] throttles outgoing calls.
pub const DEFAULT_MIN_COMPLEXITY_RESERVE: u32 = 500;

const ESTIMATED_MUTATION_COST: u32 = 15;
const ESTIMATED_QUERY_COST: u32 = 40;

fn default_min_complexity_reserve() -> u32 {
    DEFAULT_MIN_COMPLEXITY_RESERVE
}

/// GraphQL response returned by [`LinearTransport`], including Linear rate-limit headers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearGraphqlResponse {
    pub data: Value,
    #[serde(default)]
    pub errors: Vec<String>,
    /// Value of `X-RateLimit-Complexity-Remaining` if returned by Linear.
    pub complexity_remaining: Option<u32>,
    /// Epoch milliseconds (`X-RateLimit-Complexity-Reset`) when the complexity window resets.
    pub complexity_reset_ms: Option<i64>,
}

/// Pluggable async Linear GraphQL transport.
pub trait LinearTransport: Send + Sync {
    fn graphql<'a>(
        &'a self,
        query: &'a str,
        variables: Value,
        api_key: &'a str,
    ) -> BoxFuture<'a, SyncResult<LinearGraphqlResponse>>;
}

/// Returns `true` if `err` is a Linear complexity rate-limit / throttle error.
pub fn is_rate_limited_error(err: &SyncError) -> bool {
    matches!(err, SyncError::Connector(msg) if msg.starts_with("linear_rate_limited:"))
}

#[derive(Clone, Debug)]
struct ComplexityState {
    remaining: u32,
    min_reserve: u32,
    reset_at_ms: Option<i64>,
}

/// Complexity budget throttler guarding Linear's 250k/hr GraphQL complexity quota.
///
/// Whenever `remaining < min_reserve` (default `500`), calls are deferred with a
/// rate-limited error instead of exhausting Linear's API quota.
#[derive(Clone, Debug)]
pub struct ComplexityBudget {
    inner: Arc<Mutex<ComplexityState>>,
}

impl Default for ComplexityBudget {
    fn default() -> Self {
        Self::new(DEFAULT_MIN_COMPLEXITY_RESERVE)
    }
}

impl ComplexityBudget {
    pub fn new(min_reserve: u32) -> Self {
        Self::with_initial_remaining(LINEAR_HOURLY_COMPLEXITY_QUOTA, min_reserve)
    }

    pub fn with_initial_remaining(remaining: u32, min_reserve: u32) -> Self {
        Self {
            inner: Arc::new(Mutex::new(ComplexityState {
                remaining,
                min_reserve,
                reset_at_ms: None,
            })),
        }
    }

    pub fn remaining(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remaining
    }

    pub fn min_reserve(&self) -> u32 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .min_reserve
    }

    pub fn reset_at_ms(&self) -> Option<i64> {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .reset_at_ms
    }

    pub fn is_throttled(&self, current_ms: i64) -> bool {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(reset) = st.reset_at_ms
            && current_ms >= reset
        {
            st.remaining = LINEAR_HOURLY_COMPLEXITY_QUOTA;
            st.reset_at_ms = None;
        }
        st.remaining < st.min_reserve
    }

    /// Check whether enough complexity headroom remains above `min_reserve`.
    /// Deducts `estimated_cost` optimistically until the response headers arrive.
    pub fn check_and_reserve(&self, estimated_cost: u32, current_ms: i64) -> SyncResult<()> {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(reset) = st.reset_at_ms
            && current_ms >= reset
        {
            st.remaining = LINEAR_HOURLY_COMPLEXITY_QUOTA;
            st.reset_at_ms = None;
        }
        if st.remaining < st.min_reserve {
            let retry_after_ms = st
                .reset_at_ms
                .map(|r| r.saturating_sub(current_ms).max(0))
                .unwrap_or(60_000);
            tracing::warn!(
                remaining = st.remaining,
                min_reserve = st.min_reserve,
                retry_after_ms,
                "Linear GraphQL complexity budget throttled"
            );
            return Err(SyncError::Connector(format!(
                "linear_rate_limited: complexity remaining {} below min_reserve {} (retry_after_ms={retry_after_ms})",
                st.remaining, st.min_reserve
            )));
        }
        st.remaining = st.remaining.saturating_sub(estimated_cost);
        Ok(())
    }

    /// Update the tracker with authoritative complexity headers returned by Linear.
    pub fn record_response(&self, remaining: Option<u32>, reset_ms: Option<i64>) {
        let mut st = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rem) = remaining {
            st.remaining = rem;
        }
        if let Some(reset) = reset_ms {
            st.reset_at_ms = Some(reset);
        }
    }
}

/// Bidirectional mapping between Estado [`TaskStatus`] and Linear workflow state IDs/names.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearStateMap {
    pub backlog_state_id: String,
    pub todo_state_id: String,
    pub in_progress_state_id: String,
    pub in_review_state_id: String,
    pub done_state_id: String,
    pub canceled_state_id: String,
}

impl Default for LinearStateMap {
    fn default() -> Self {
        Self {
            backlog_state_id: "state_backlog".into(),
            todo_state_id: "state_todo".into(),
            in_progress_state_id: "state_in_progress".into(),
            in_review_state_id: "state_in_review".into(),
            done_state_id: "state_done".into(),
            canceled_state_id: "state_canceled".into(),
        }
    }
}

impl LinearStateMap {
    /// Map an Estado [`TaskStatus`] to the configured Linear workflow state ID.
    pub fn status_to_state_id(&self, status: TaskStatus) -> &str {
        match status {
            TaskStatus::Defined => &self.todo_state_id,
            TaskStatus::InProgress => &self.in_progress_state_id,
            TaskStatus::InReview => &self.in_review_state_id,
            TaskStatus::Stalled | TaskStatus::Failed => &self.backlog_state_id,
            TaskStatus::Done => &self.done_state_id,
            TaskStatus::Cancelled => &self.canceled_state_id,
        }
    }

    /// Map a Linear workflow state name and/or `type` (`backlog|unstarted|started|completed|canceled`)
    /// to an Estado [`TaskStatus`].
    pub fn linear_state_to_task_status(
        &self,
        state_name: &str,
        state_type: Option<&str>,
    ) -> TaskStatus {
        let lower_name = state_name.trim().to_ascii_lowercase();
        if lower_name.contains("review") {
            return TaskStatus::InReview;
        }
        if lower_name == "done" || lower_name == "completed" {
            return TaskStatus::Done;
        }
        if lower_name == "canceled" || lower_name == "cancelled" || lower_name == "duplicate" {
            return TaskStatus::Cancelled;
        }
        if lower_name == "in progress" || lower_name == "started" {
            return TaskStatus::InProgress;
        }
        if lower_name == "backlog" || lower_name == "todo" || lower_name == "triage" {
            return TaskStatus::Defined;
        }
        match state_type.map(|t| t.trim().to_ascii_lowercase()).as_deref() {
            Some("completed") => TaskStatus::Done,
            Some("canceled") | Some("cancelled") => TaskStatus::Cancelled,
            Some("started") => TaskStatus::InProgress,
            _ => TaskStatus::Defined,
        }
    }

    /// Convert a Linear workflow state into coarse [`ExternalIssueState`].
    pub fn linear_state_to_external(
        &self,
        state_name: &str,
        state_type: Option<&str>,
    ) -> ExternalIssueState {
        match self.linear_state_to_task_status(state_name, state_type) {
            TaskStatus::Done | TaskStatus::Cancelled => ExternalIssueState::Closed,
            _ => ExternalIssueState::Open,
        }
    }
}

/// Convert Estado priority (`0=P0 .. 3=P3`) to Linear priority (`1=Urgent, 2=High, 3=Normal, 4=Low`).
pub fn estado_priority_to_linear(priority: u8) -> u8 {
    match priority {
        0 => 1,
        1 => 2,
        2 => 3,
        3 => 4,
        _ => 0,
    }
}

/// Convert Linear priority (`1=Urgent..4=Low, 0=None`) to Estado priority (`0=P0..3=P3`).
pub fn linear_priority_to_estado(linear_priority: u8) -> u8 {
    match linear_priority {
        1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        _ => 2,
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinearConfig {
    pub team_id: String,
    pub team_key: String,
    pub api_key: String,
    #[serde(default)]
    pub state_map: LinearStateMap,
    #[serde(default = "default_min_complexity_reserve")]
    pub min_complexity_reserve: u32,
}

impl LinearConfig {
    pub fn new(
        team_id: impl Into<String>,
        team_key: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        Self {
            team_id: team_id.into(),
            team_key: team_key.into(),
            api_key: api_key.into(),
            state_map: LinearStateMap::default(),
            min_complexity_reserve: DEFAULT_MIN_COMPLEXITY_RESERVE,
        }
    }
}

const ISSUE_CREATE_MUTATION: &str = r#"
mutation IssueCreate($input: IssueCreateInput!) {
  issueCreate(input: $input) {
    success
    issue {
      id
      identifier
      number
      url
      parent { id number }
    }
  }
}
"#;

const ISSUE_UPDATE_MUTATION: &str = r#"
mutation IssueUpdate($id: String!, $input: IssueUpdateInput!) {
  issueUpdate(id: $id, input: $input) {
    success
    issue {
      id
      identifier
      number
      url
      parent { id number }
    }
  }
}
"#;

const COMMENT_CREATE_MUTATION: &str = r#"
mutation CommentCreate($input: CommentCreateInput!) {
  commentCreate(input: $input) {
    success
    comment {
      id
      url
    }
  }
}
"#;

const ISSUE_BY_NUMBER_QUERY: &str = r#"
query IssueByNumber($teamId: String!, $number: Float!) {
  team(id: $teamId) {
    issues(filter: { number: { eq: $number } }, first: 1) {
      nodes {
        id
        number
      }
    }
  }
}
"#;

const TEAM_ISSUES_UPDATED_QUERY: &str = r#"
query TeamIssuesUpdated($teamId: String!, $updatedAfter: DateTimeOrDuration) {
  team(id: $teamId) {
    issues(filter: { updatedAt: { gt: $updatedAfter } }) {
      nodes {
        id
        identifier
        number
        url
        title
        description
        priority
        updatedAt
        state {
          id
          name
          type
        }
        parent {
          id
          number
        }
        creator {
          id
          name
          displayName
        }
        updatedBy {
          id
          name
          displayName
        }
        labels {
          nodes {
            name
          }
        }
        comments {
          nodes {
            id
            url
            body
            createdAt
            updatedAt
            user {
              id
              name
              displayName
            }
          }
        }
      }
    }
  }
}
"#;

/// Bidirectional Linear GraphQL connector with Complexity Budget Throttling.
pub struct LinearConnector<T: LinearTransport> {
    config: LinearConfig,
    transport: T,
    budget: ComplexityBudget,
    issue_id_by_number: Mutex<HashMap<u64, String>>,
}

impl<T: LinearTransport> LinearConnector<T> {
    pub fn new(config: LinearConfig, transport: T) -> Self {
        let budget = ComplexityBudget::new(config.min_complexity_reserve);
        Self {
            config,
            transport,
            budget,
            issue_id_by_number: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_budget(config: LinearConfig, transport: T, budget: ComplexityBudget) -> Self {
        Self {
            config,
            transport,
            budget,
            issue_id_by_number: Mutex::new(HashMap::new()),
        }
    }

    pub fn config(&self) -> &LinearConfig {
        &self.config
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    pub fn budget(&self) -> &ComplexityBudget {
        &self.budget
    }

    /// Seed the local `number -> issue_id` cache for parent/sub-issue linking.
    pub fn cache_issue_number(&self, number: u64, issue_id: impl Into<String>) {
        self.issue_id_by_number
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(number, issue_id.into());
    }

    async fn execute_graphql(
        &self,
        query: &str,
        variables: Value,
        estimated_cost: u32,
    ) -> SyncResult<LinearGraphqlResponse> {
        self.budget.check_and_reserve(estimated_cost, now_ms())?;
        let resp = self
            .transport
            .graphql(query, variables, &self.config.api_key)
            .await?;
        self.budget
            .record_response(resp.complexity_remaining, resp.complexity_reset_ms);
        if !resp.errors.is_empty() {
            return Err(SyncError::Connector(format!(
                "Linear GraphQL errors: {}",
                resp.errors.join("; ")
            )));
        }
        Ok(resp)
    }

    async fn resolve_parent_id(&self, parent_number: u64) -> SyncResult<Option<String>> {
        if let Some(cached) = self
            .issue_id_by_number
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&parent_number)
            .cloned()
        {
            return Ok(Some(cached));
        }

        let resp = self
            .execute_graphql(
                ISSUE_BY_NUMBER_QUERY,
                json!({
                    "teamId": self.config.team_id,
                    "number": parent_number,
                }),
                ESTIMATED_MUTATION_COST,
            )
            .await?;

        let found_id = resp
            .data
            .pointer("/team/issues/nodes/0/id")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(ref id) = found_id {
            self.cache_issue_number(parent_number, id.clone());
        }
        Ok(found_id)
    }
}

fn infer_priority_from_labels(labels: &[String]) -> Option<u8> {
    for lbl in labels {
        let lower = lbl.trim().to_ascii_lowercase();
        match lower.as_str() {
            "p0" | "priority:p0" | "urgent" => return Some(estado_priority_to_linear(0)),
            "p1" | "priority:p1" | "high" => return Some(estado_priority_to_linear(1)),
            "p2" | "priority:p2" | "normal" => return Some(estado_priority_to_linear(2)),
            "p3" | "priority:p3" | "low" => return Some(estado_priority_to_linear(3)),
            _ => {}
        }
    }
    None
}

impl<T: LinearTransport> SyncConnector for LinearConnector<T> {
    fn provider(&self) -> SyncProvider {
        SyncProvider::Linear
    }

    fn push_issue<'a>(
        &'a self,
        req: PushIssueRequest,
    ) -> BoxFuture<'a, SyncResult<PushIssueOutcome>> {
        Box::pin(async move {
            let parent_id = if let Some(parent_num) = req.parent_external_number {
                self.resolve_parent_id(parent_num).await?
            } else {
                None
            };

            let state_id = match req.state {
                ExternalIssueState::Closed => {
                    self.config.state_map.status_to_state_id(TaskStatus::Done)
                }
                ExternalIssueState::Open => {
                    if req.existing_external_id.is_some() {
                        self.config
                            .state_map
                            .status_to_state_id(TaskStatus::InProgress)
                    } else {
                        self.config
                            .state_map
                            .status_to_state_id(TaskStatus::Defined)
                    }
                }
            };
            let priority = infer_priority_from_labels(&req.labels);

            let issue_node = if let Some(existing_id) = req.existing_external_id {
                let mut input = serde_json::Map::new();
                input.insert("title".into(), json!(req.title));
                input.insert("description".into(), json!(req.body));
                input.insert("stateId".into(), json!(state_id));
                if let Some(pid) = parent_id {
                    input.insert("parentId".into(), json!(pid));
                }
                if let Some(prio) = priority {
                    input.insert("priority".into(), json!(prio));
                }
                let resp = self
                    .execute_graphql(
                        ISSUE_UPDATE_MUTATION,
                        json!({ "id": existing_id, "input": Value::Object(input) }),
                        ESTIMATED_MUTATION_COST,
                    )
                    .await?;
                resp.data
                    .pointer("/issueUpdate/issue")
                    .cloned()
                    .ok_or_else(|| {
                        SyncError::Connector("missing issueUpdate.issue in Linear response".into())
                    })?
            } else {
                let mut input = serde_json::Map::new();
                input.insert("teamId".into(), json!(self.config.team_id));
                input.insert("title".into(), json!(req.title));
                input.insert("description".into(), json!(req.body));
                input.insert("stateId".into(), json!(state_id));
                if let Some(pid) = parent_id {
                    input.insert("parentId".into(), json!(pid));
                }
                if let Some(prio) = priority {
                    input.insert("priority".into(), json!(prio));
                }
                if !req.labels.is_empty() {
                    input.insert("labelNames".into(), json!(req.labels));
                }
                let resp = self
                    .execute_graphql(
                        ISSUE_CREATE_MUTATION,
                        json!({ "input": Value::Object(input) }),
                        ESTIMATED_MUTATION_COST,
                    )
                    .await?;
                resp.data
                    .pointer("/issueCreate/issue")
                    .cloned()
                    .ok_or_else(|| {
                        SyncError::Connector("missing issueCreate.issue in Linear response".into())
                    })?
            };

            let external_id = issue_node
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| SyncError::Connector("missing issue id in Linear response".into()))?
                .to_string();
            let external_number = issue_node.get("number").and_then(Value::as_u64);
            let external_url = issue_node
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();

            if let Some(num) = external_number {
                self.cache_issue_number(num, external_id.clone());
            }

            Ok(PushIssueOutcome {
                external_id,
                external_number,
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
            let resp = self
                .execute_graphql(
                    COMMENT_CREATE_MUTATION,
                    json!({
                        "input": {
                            "issueId": req.issue_external_id,
                            "body": req.body,
                        }
                    }),
                    ESTIMATED_MUTATION_COST,
                )
                .await?;
            let node = resp.data.pointer("/commentCreate/comment").ok_or_else(|| {
                SyncError::Connector("missing commentCreate.comment in Linear response".into())
            })?;
            let external_id = node
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    SyncError::Connector("missing comment id in Linear response".into())
                })?
                .to_string();
            let external_url = node
                .get("url")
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
        _etag: Option<&'a str>,
    ) -> BoxFuture<'a, SyncResult<PullBatch>> {
        Box::pin(async move {
            let resp = self
                .execute_graphql(
                    TEAM_ISSUES_UPDATED_QUERY,
                    json!({
                        "teamId": self.config.team_id,
                        "updatedAfter": cursor,
                    }),
                    ESTIMATED_QUERY_COST,
                )
                .await?;

            let nodes = resp
                .data
                .pointer("/team/issues/nodes")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();

            let mut issues = Vec::new();
            let mut comments = Vec::new();
            let mut max_updated: Option<String> = cursor.map(str::to_string);

            for item in nodes {
                let external_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let number = item.get("number").and_then(Value::as_u64);
                if let Some(num) = number
                    && !external_id.is_empty()
                {
                    self.cache_issue_number(num, external_id.clone());
                }
                let external_url = item
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let title = item
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let body = item
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let state_name = item
                    .pointer("/state/name")
                    .and_then(Value::as_str)
                    .unwrap_or("Todo");
                let state_type = item.pointer("/state/type").and_then(Value::as_str);
                let state = self
                    .config
                    .state_map
                    .linear_state_to_external(state_name, state_type);

                let labels = item
                    .pointer("/labels/nodes")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|l| {
                                l.get("name").and_then(Value::as_str).map(str::to_string)
                            })
                            .collect()
                    })
                    .unwrap_or_default();

                let parent_external_number = item.pointer("/parent/number").and_then(Value::as_u64);

                let creator_id = item
                    .pointer("/creator/id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let creator_handle = item
                    .pointer("/creator/displayName")
                    .or_else(|| item.pointer("/creator/name"))
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let editor_id = item
                    .pointer("/updatedBy/id")
                    .and_then(Value::as_str)
                    .map(str::to_string);

                if let Some(updated_str) = item.get("updatedAt").and_then(Value::as_str)
                    && max_updated.as_deref().is_none_or(|prev| updated_str > prev)
                {
                    max_updated = Some(updated_str.to_string());
                }

                // Collect nested issue comments
                if let Some(c_nodes) = item.pointer("/comments/nodes").and_then(Value::as_array) {
                    for c in c_nodes {
                        let c_id = c
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let c_url = c
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or(&external_url)
                            .to_string();
                        let c_body = c
                            .get("body")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let c_uid = c
                            .pointer("/user/id")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string();
                        let c_handle = c
                            .pointer("/user/displayName")
                            .or_else(|| c.pointer("/user/name"))
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        comments.push(ExternalComment {
                            external_id: c_id,
                            issue_external_id: external_id.clone(),
                            external_url: c_url,
                            body: c_body,
                            author: InboundAuthor {
                                provider: "linear".into(),
                                external_user_id: c_uid,
                                external_handle: c_handle,
                                editor_external_user_id: None,
                                is_repo_collaborator: false,
                            },
                            created_at_ms: c
                                .get("createdAtMs")
                                .and_then(Value::as_i64)
                                .unwrap_or(0),
                            updated_at_ms: c
                                .get("updatedAtMs")
                                .and_then(Value::as_i64)
                                .unwrap_or(0),
                        });
                    }
                }

                issues.push(ExternalIssue {
                    external_id,
                    external_number: number,
                    external_url,
                    title,
                    body,
                    state,
                    labels,
                    parent_external_number,
                    author: InboundAuthor {
                        provider: "linear".into(),
                        external_user_id: creator_id,
                        external_handle: creator_handle,
                        editor_external_user_id: editor_id,
                        is_repo_collaborator: false,
                    },
                    updated_at_ms: item.get("updatedAtMs").and_then(Value::as_i64).unwrap_or(0),
                });
            }

            Ok(PullBatch {
                issues,
                comments,
                next_cursor: max_updated,
                next_etag: None,
                not_modified: false,
            })
        })
    }
}

// ---------------------------------------------------------------------------
// MockLinearTransport for deterministic end-to-end tests
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct MockLinearIssue {
    pub id: String,
    pub number: u64,
    pub identifier: String,
    pub title: String,
    pub description: String,
    pub state_id: String,
    pub state_name: String,
    pub state_type: String,
    pub priority: u8,
    pub parent_id: Option<String>,
    pub labels: Vec<String>,
    pub creator_id: String,
    pub creator_name: String,
    pub updated_by_id: Option<String>,
    pub updated_at: String,
}

#[derive(Clone, Debug)]
pub struct MockLinearComment {
    pub id: String,
    pub issue_id: String,
    pub body: String,
    pub user_id: String,
    pub user_name: String,
    pub created_at: String,
}

#[derive(Clone, Debug)]
pub struct RecordedGraphqlCall {
    pub query: String,
    pub variables: Value,
    pub api_key: String,
}

struct MockLinearState {
    next_number: u64,
    next_comment_id: u64,
    issues: Vec<MockLinearIssue>,
    comments: Vec<MockLinearComment>,
    calls: Vec<RecordedGraphqlCall>,
    default_user_id: String,
    default_user_name: String,
    complexity_remaining: u32,
    complexity_cost_per_call: u32,
    complexity_reset_ms: Option<i64>,
}

/// Rich in-memory Linear GraphQL mock transport supporting issue create/update,
/// parent/sub-issue linking (`parentId`), comments, `updatedAt` cursor filtering,
/// immutable creator/`updatedBy` IDs, and complexity headers.
#[derive(Clone)]
pub struct MockLinearTransport {
    team_key: String,
    state: Arc<Mutex<MockLinearState>>,
}

impl MockLinearTransport {
    pub fn new(team_key: impl Into<String>) -> Self {
        Self {
            team_key: team_key.into(),
            state: Arc::new(Mutex::new(MockLinearState {
                next_number: 1,
                next_comment_id: 1,
                issues: Vec::new(),
                comments: Vec::new(),
                calls: Vec::new(),
                default_user_id: "lin_usr_maya".into(),
                default_user_name: "Maya".into(),
                complexity_remaining: LINEAR_HOURLY_COMPLEXITY_QUOTA,
                complexity_cost_per_call: 25,
                complexity_reset_ms: None,
            })),
        }
    }

    pub fn set_default_user(&self, user_id: impl Into<String>, user_name: impl Into<String>) {
        let mut st = self.state.lock().unwrap();
        st.default_user_id = user_id.into();
        st.default_user_name = user_name.into();
    }

    pub fn set_complexity_remaining(&self, remaining: u32) {
        self.state.lock().unwrap().complexity_remaining = remaining;
    }

    pub fn set_complexity_cost_per_call(&self, cost: u32) {
        self.state.lock().unwrap().complexity_cost_per_call = cost;
    }

    pub fn set_complexity_reset_ms(&self, reset_ms: Option<i64>) {
        self.state.lock().unwrap().complexity_reset_ms = reset_ms;
    }

    pub fn seed_issue(&self, issue: MockLinearIssue) {
        let mut st = self.state.lock().unwrap();
        st.next_number = st.next_number.max(issue.number + 1);
        st.issues.push(issue);
    }

    pub fn seed_comment(&self, comment: MockLinearComment) {
        let mut st = self.state.lock().unwrap();
        st.comments.push(comment);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn edit_issue_remotely(
        &self,
        issue_id: &str,
        editor_id: &str,
        new_title: Option<&str>,
        new_description: Option<&str>,
        new_state_name: Option<&str>,
        new_state_type: Option<&str>,
        new_updated_at: &str,
    ) {
        let mut st = self.state.lock().unwrap();
        if let Some(iss) = st.issues.iter_mut().find(|i| i.id == issue_id) {
            if let Some(t) = new_title {
                iss.title = t.to_string();
            }
            if let Some(d) = new_description {
                iss.description = d.to_string();
            }
            if let Some(sn) = new_state_name {
                iss.state_name = sn.to_string();
            }
            if let Some(st_type) = new_state_type {
                iss.state_type = st_type.to_string();
            }
            iss.updated_by_id = Some(editor_id.to_string());
            iss.updated_at = new_updated_at.to_string();
        }
    }

    pub fn issues_snapshot(&self) -> Vec<MockLinearIssue> {
        self.state.lock().unwrap().issues.clone()
    }

    pub fn comments_snapshot(&self) -> Vec<MockLinearComment> {
        self.state.lock().unwrap().comments.clone()
    }

    pub fn recorded_calls(&self) -> Vec<RecordedGraphqlCall> {
        self.state.lock().unwrap().calls.clone()
    }
}

fn state_meta_from_id(state_id: &str) -> (&'static str, &'static str) {
    match state_id {
        "state_done" => ("Done", "completed"),
        "state_canceled" => ("Canceled", "canceled"),
        "state_in_review" => ("In Review", "started"),
        "state_in_progress" => ("In Progress", "started"),
        "state_backlog" => ("Backlog", "backlog"),
        _ => ("Todo", "unstarted"),
    }
}

impl LinearTransport for MockLinearTransport {
    fn graphql<'a>(
        &'a self,
        query: &'a str,
        variables: Value,
        api_key: &'a str,
    ) -> BoxFuture<'a, SyncResult<LinearGraphqlResponse>> {
        Box::pin(async move {
            let mut st = self.state.lock().unwrap();
            st.calls.push(RecordedGraphqlCall {
                query: query.to_string(),
                variables: variables.clone(),
                api_key: api_key.to_string(),
            });

            let cost = st.complexity_cost_per_call;
            st.complexity_remaining = st.complexity_remaining.saturating_sub(cost);
            let rem = Some(st.complexity_remaining);
            let reset = st.complexity_reset_ms;

            if query.contains("mutation IssueCreate") {
                let input = variables.get("input").cloned().unwrap_or(Value::Null);
                let num = st.next_number;
                st.next_number += 1;
                let id = format!("lin_iss_{num}");
                let identifier = format!("{}-{num}", self.team_key);
                let state_id = input
                    .get("stateId")
                    .and_then(Value::as_str)
                    .unwrap_or("state_todo")
                    .to_string();
                let (state_name, state_type) = state_meta_from_id(&state_id);
                let parent_id = input
                    .get("parentId")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let parent_num = parent_id
                    .as_deref()
                    .and_then(|pid| st.issues.iter().find(|i| i.id == pid).map(|i| i.number));
                let labels = input
                    .get("labelNames")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();

                let issue = MockLinearIssue {
                    id: id.clone(),
                    number: num,
                    identifier: identifier.clone(),
                    title: input
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    description: input
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    state_id,
                    state_name: state_name.into(),
                    state_type: state_type.into(),
                    priority: input.get("priority").and_then(Value::as_u64).unwrap_or(3) as u8,
                    parent_id: parent_id.clone(),
                    labels,
                    creator_id: st.default_user_id.clone(),
                    creator_name: st.default_user_name.clone(),
                    updated_by_id: Some(st.default_user_id.clone()),
                    updated_at: format!("2026-12-15T18:00:{num:02}Z"),
                };
                let url = format!("https://linear.app/estado/issue/{identifier}");
                st.issues.push(issue);
                return Ok(LinearGraphqlResponse {
                    data: json!({
                        "issueCreate": {
                            "success": true,
                            "issue": {
                                "id": id,
                                "identifier": identifier,
                                "number": num,
                                "url": url,
                                "parent": parent_id.map(|pid| json!({ "id": pid, "number": parent_num })),
                            }
                        }
                    }),
                    errors: vec![],
                    complexity_remaining: rem,
                    complexity_reset_ms: reset,
                });
            }

            if query.contains("mutation IssueUpdate") {
                let id = variables
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let input = variables.get("input").cloned().unwrap_or(Value::Null);
                let mut found = None;
                for iss in &mut st.issues {
                    if iss.id == id {
                        if let Some(t) = input.get("title").and_then(Value::as_str) {
                            iss.title = t.to_string();
                        }
                        if let Some(d) = input.get("description").and_then(Value::as_str) {
                            iss.description = d.to_string();
                        }
                        if let Some(sid) = input.get("stateId").and_then(Value::as_str) {
                            iss.state_id = sid.to_string();
                            let (sn, stp) = state_meta_from_id(sid);
                            iss.state_name = sn.into();
                            iss.state_type = stp.into();
                        }
                        if let Some(pid) = input.get("parentId").and_then(Value::as_str) {
                            iss.parent_id = Some(pid.to_string());
                        }
                        if let Some(prio) = input.get("priority").and_then(Value::as_u64) {
                            iss.priority = prio as u8;
                        }
                        found = Some((iss.id.clone(), iss.identifier.clone(), iss.number));
                        break;
                    }
                }
                let Some((id, identifier, num)) = found else {
                    return Ok(LinearGraphqlResponse {
                        data: Value::Null,
                        errors: vec![format!("issue {id} not found")],
                        complexity_remaining: rem,
                        complexity_reset_ms: reset,
                    });
                };
                return Ok(LinearGraphqlResponse {
                    data: json!({
                        "issueUpdate": {
                            "success": true,
                            "issue": {
                                "id": id,
                                "identifier": identifier,
                                "number": num,
                                "url": format!("https://linear.app/estado/issue/{identifier}"),
                            }
                        }
                    }),
                    errors: vec![],
                    complexity_remaining: rem,
                    complexity_reset_ms: reset,
                });
            }

            if query.contains("mutation CommentCreate") {
                let input = variables.get("input").cloned().unwrap_or(Value::Null);
                let issue_id = input
                    .get("issueId")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let body = input
                    .get("body")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let cid_num = st.next_comment_id;
                st.next_comment_id += 1;
                let cid = format!("lin_cmt_{cid_num}");
                let url = format!("https://linear.app/estado/comment/{cid}");
                let comment = MockLinearComment {
                    id: cid.clone(),
                    issue_id,
                    body,
                    user_id: st.default_user_id.clone(),
                    user_name: st.default_user_name.clone(),
                    created_at: format!("2026-12-15T18:05:{cid_num:02}Z"),
                };
                st.comments.push(comment);
                return Ok(LinearGraphqlResponse {
                    data: json!({
                        "commentCreate": {
                            "success": true,
                            "comment": {
                                "id": cid,
                                "url": url,
                            }
                        }
                    }),
                    errors: vec![],
                    complexity_remaining: rem,
                    complexity_reset_ms: reset,
                });
            }

            if query.contains("query IssueByNumber") {
                let num = variables.get("number").and_then(Value::as_u64).unwrap_or(0);
                let nodes: Vec<Value> = st
                    .issues
                    .iter()
                    .filter(|i| i.number == num)
                    .map(|i| json!({ "id": i.id, "number": i.number }))
                    .collect();
                return Ok(LinearGraphqlResponse {
                    data: json!({
                        "team": { "issues": { "nodes": nodes } }
                    }),
                    errors: vec![],
                    complexity_remaining: rem,
                    complexity_reset_ms: reset,
                });
            }

            if query.contains("query TeamIssuesUpdated") {
                let updated_after = variables.get("updatedAfter").and_then(Value::as_str);
                let issue_number_map: HashMap<String, u64> =
                    st.issues.iter().map(|i| (i.id.clone(), i.number)).collect();
                let nodes: Vec<Value> = st
                    .issues
                    .iter()
                    .filter(|i| {
                        updated_after.is_none_or(|cursor| i.updated_at.as_str() > cursor)
                    })
                    .map(|i| {
                        let parent_json = i.parent_id.as_ref().map(|pid| {
                            json!({
                                "id": pid,
                                "number": issue_number_map.get(pid).copied(),
                            })
                        });
                        let comments_json: Vec<Value> = st
                            .comments
                            .iter()
                            .filter(|c| c.issue_id == i.id)
                            .map(|c| {
                                json!({
                                    "id": c.id,
                                    "url": format!("https://linear.app/estado/comment/{}", c.id),
                                    "body": c.body,
                                    "createdAt": c.created_at,
                                    "updatedAt": c.created_at,
                                    "user": {
                                        "id": c.user_id,
                                        "name": c.user_name,
                                        "displayName": c.user_name,
                                    }
                                })
                            })
                            .collect();
                        json!({
                            "id": i.id,
                            "identifier": i.identifier,
                            "number": i.number,
                            "url": format!("https://linear.app/estado/issue/{}", i.identifier),
                            "title": i.title,
                            "description": i.description,
                            "priority": i.priority,
                            "updatedAt": i.updated_at,
                            "state": {
                                "id": i.state_id,
                                "name": i.state_name,
                                "type": i.state_type,
                            },
                            "parent": parent_json,
                            "creator": {
                                "id": i.creator_id,
                                "name": i.creator_name,
                                "displayName": i.creator_name,
                            },
                            "updatedBy": i.updated_by_id.as_ref().map(|uid| json!({
                                "id": uid,
                                "name": uid,
                                "displayName": uid,
                            })),
                            "labels": {
                                "nodes": i.labels.iter().map(|l| json!({ "name": l })).collect::<Vec<_>>()
                            },
                            "comments": { "nodes": comments_json },
                        })
                    })
                    .collect();

                return Ok(LinearGraphqlResponse {
                    data: json!({
                        "team": { "issues": { "nodes": nodes } }
                    }),
                    errors: vec![],
                    complexity_remaining: rem,
                    complexity_reset_ms: reset,
                });
            }

            Err(SyncError::Connector(format!(
                "MockLinearTransport: unsupported GraphQL query: {query}"
            )))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_map_and_priority_conversions() {
        let map = LinearStateMap::default();
        assert_eq!(map.status_to_state_id(TaskStatus::Defined), "state_todo");
        assert_eq!(
            map.status_to_state_id(TaskStatus::InProgress),
            "state_in_progress"
        );
        assert_eq!(
            map.status_to_state_id(TaskStatus::InReview),
            "state_in_review"
        );
        assert_eq!(map.status_to_state_id(TaskStatus::Done), "state_done");
        assert_eq!(
            map.status_to_state_id(TaskStatus::Cancelled),
            "state_canceled"
        );

        assert_eq!(
            map.linear_state_to_task_status("In Review", Some("started")),
            TaskStatus::InReview
        );
        assert_eq!(
            map.linear_state_to_task_status("Done", Some("completed")),
            TaskStatus::Done
        );
        assert_eq!(
            map.linear_state_to_task_status("Canceled", Some("canceled")),
            TaskStatus::Cancelled
        );

        for p in 0..=3 {
            assert_eq!(linear_priority_to_estado(estado_priority_to_linear(p)), p);
        }
    }

    #[test]
    fn complexity_budget_throttles_below_min_reserve_and_resets() {
        let budget = ComplexityBudget::with_initial_remaining(520, 500);
        assert!(budget.check_and_reserve(15, 1_000).is_ok());
        assert_eq!(budget.remaining(), 505);

        // Simulate Linear reporting 450 remaining with reset at t=10_000
        budget.record_response(Some(450), Some(10_000));
        assert!(budget.is_throttled(2_000));
        let err = budget.check_and_reserve(15, 2_000).unwrap_err();
        assert!(is_rate_limited_error(&err));

        // Once reset timestamp passes, quota restores cleanly
        assert!(!budget.is_throttled(10_000));
        assert!(budget.check_and_reserve(15, 10_000).is_ok());
    }
}
