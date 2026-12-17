//! Official first-party CLI adapters for `estado runner` (Phase 2b / 77.4).
//!
//! Supported adapters:
//! - [`CodexExecAdapter`]: `codex exec --json` / `codex exec resume <sid> --json`
//! - [`CodexAppServerAdapter`]: `codex app-server` JSON-RPC 2.0 stream (including
//!   explicit `approval/request` notifications)
//! - [`ClaudePrintAdapter`]: opt-in API-key `claude -p --output-format stream-json`
//!   with `--resume <sid>`
//! - [`MockAdapter`]: deterministic scripted adapter for unit and integration tests

use crate::error::{RunnerError, RunnerResult};
use crate::native_wake::{ApprovalSource, normalize_single_line};
use crate::tos::CLOUD_BILLING_FLAG_VARS;
use futures_util::future::BoxFuture as FuturesBoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Object-safe boxed future alias used by runner traits.
pub type BoxFuture<'a, T> = FuturesBoxFuture<'a, T>;

/// Request passed to an [`AgentAdapter`] for one turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterTurnRequest {
    pub workdir: PathBuf,
    pub prompt: String,
    pub resume_session_id: Option<String>,
    pub env_overrides: Vec<(String, String)>,
}

/// Command-line specification built by [`AgentAdapter::build_command`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterCommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub workdir: PathBuf,
    pub env: Vec<(String, String)>,
    pub stdin_payload: Option<String>,
}

/// Streaming events emitted by an [`AgentAdapter`] during a turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AdapterEvent {
    SessionStarted(String),
    OutputDelta(String),
    ApprovalRequested { summary: String },
    Completed { summary: String, exit_code: i32 },
    Failed(String),
}

/// Final settled result returned by [`AgentAdapter::run_turn`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterTurnResult {
    pub session_id: Option<String>,
    pub summary: String,
    pub exit_code: i32,
}

/// Async CLI adapter abstraction invoked by [`crate::daemon::RunnerDaemon`].
pub trait AgentAdapter: Send + Sync {
    /// Stable adapter identifier (e.g. `"codex_exec"`, `"codex_app_server"`, `"claude_print"`).
    fn name(&self) -> &'static str;

    /// Approval detection source advertised when this adapter emits [`AdapterEvent::ApprovalRequested`].
    fn approval_source(&self) -> ApprovalSource {
        ApprovalSource::HookExact
    }

    /// Build the concrete CLI command and optional stdin payload for `req`.
    fn build_command(&self, req: &AdapterTurnRequest) -> RunnerResult<AdapterCommandSpec>;

    /// Execute one turn, streaming parsed [`AdapterEvent`]s to `event_tx`.
    fn run_turn<'a>(
        &'a self,
        req: &'a AdapterTurnRequest,
        event_tx: mpsc::Sender<AdapterEvent>,
    ) -> BoxFuture<'a, RunnerResult<AdapterTurnResult>>;
}

// ---------------------------------------------------------------------------
// 1. CodexExecAdapter (`codex exec --json` / `codex exec resume <sid> --json`)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CodexExecAdapter {
    pub binary: String,
    pub extra_args: Vec<String>,
}

impl Default for CodexExecAdapter {
    fn default() -> Self {
        Self {
            binary: "codex".to_string(),
            extra_args: Vec::new(),
        }
    }
}

impl CodexExecAdapter {
    pub fn new(binary: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
            extra_args: Vec::new(),
        }
    }

    /// Parse one JSONL line emitted by `codex exec --json`.
    pub fn parse_line(line: &str) -> Vec<AdapterEvent> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            return vec![AdapterEvent::OutputDelta(trimmed.to_string())];
        };

        let mut events = Vec::new();
        let kind = v
            .get("type")
            .or_else(|| v.get("event"))
            .and_then(Value::as_str)
            .unwrap_or("");

        match kind {
            "thread.started" | "session.started" => {
                if let Some(id) = v
                    .get("thread_id")
                    .or_else(|| v.get("session_id"))
                    .or_else(|| v.get("id"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    events.push(AdapterEvent::SessionStarted(id.to_string()));
                }
            }
            "item.completed" | "item.updated" => {
                if let Some(item) = v.get("item")
                    && let Some(text) = extract_text_field(item)
                {
                    events.push(AdapterEvent::OutputDelta(text));
                }
            }
            "agent_message" | "message" | "output_text.delta" | "response.output_text.delta" => {
                if let Some(text) = extract_text_field(&v) {
                    events.push(AdapterEvent::OutputDelta(text));
                }
            }
            "approval.requested" | "approval_required" | "permission_request" => {
                let summary = extract_approval_summary(&v)
                    .unwrap_or_else(|| "Codex requested approval".to_string());
                events.push(AdapterEvent::ApprovalRequested { summary });
            }
            "turn.completed" | "completed" => {
                let summary = extract_text_field(&v).unwrap_or_else(|| "turn completed".into());
                events.push(AdapterEvent::Completed {
                    summary,
                    exit_code: 0,
                });
            }
            "turn.failed" | "error" => {
                let msg = v
                    .get("error")
                    .and_then(|e| e.get("message").or(Some(e)))
                    .and_then(Value::as_str)
                    .or_else(|| v.get("message").and_then(Value::as_str))
                    .unwrap_or("codex exec failed")
                    .to_string();
                events.push(AdapterEvent::Failed(msg));
            }
            _ => {
                if let Some(text) = extract_text_field(&v) {
                    events.push(AdapterEvent::OutputDelta(text));
                }
            }
        }

        events
    }
}

impl AgentAdapter for CodexExecAdapter {
    fn name(&self) -> &'static str {
        "codex_exec"
    }

    fn build_command(&self, req: &AdapterTurnRequest) -> RunnerResult<AdapterCommandSpec> {
        let mut args = vec!["exec".to_string()];
        if let Some(sid) = req.resume_session_id.as_deref().filter(|s| !s.is_empty()) {
            args.push("resume".to_string());
            args.push(sid.to_string());
        }
        args.push("--json".to_string());
        args.extend(self.extra_args.iter().cloned());
        args.push(req.prompt.clone());

        Ok(AdapterCommandSpec {
            program: self.binary.clone(),
            args,
            workdir: req.workdir.clone(),
            env: req.env_overrides.clone(),
            stdin_payload: None,
        })
    }

    fn run_turn<'a>(
        &'a self,
        req: &'a AdapterTurnRequest,
        event_tx: mpsc::Sender<AdapterEvent>,
    ) -> BoxFuture<'a, RunnerResult<AdapterTurnResult>> {
        Box::pin(async move {
            let spec = self.build_command(req)?;
            run_process_line_stream(spec, event_tx, Self::parse_line).await
        })
    }
}

// ---------------------------------------------------------------------------
// 2. CodexAppServerAdapter (`codex app-server` JSON-RPC 2.0)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CodexAppServerAdapter {
    pub binary: String,
    pub extra_args: Vec<String>,
}

impl Default for CodexAppServerAdapter {
    fn default() -> Self {
        Self {
            binary: "codex".to_string(),
            extra_args: Vec::new(),
        }
    }
}

impl CodexAppServerAdapter {
    pub fn new(binary: impl Into<String>) -> Self {
        Self {
            binary: binary.into(),
            extra_args: Vec::new(),
        }
    }

    /// Build the JSON-RPC 2.0 request line sent to `codex app-server` stdin.
    pub fn build_turn_request_json(req: &AdapterTurnRequest, request_id: u64) -> Value {
        let mut params = serde_json::Map::new();
        params.insert("prompt".into(), json!(req.prompt));
        params.insert("cwd".into(), json!(req.workdir.to_string_lossy()));
        if let Some(sid) = req.resume_session_id.as_deref().filter(|s| !s.is_empty()) {
            params.insert("threadId".into(), json!(sid));
        }
        json!({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "turn/start",
            "params": Value::Object(params),
        })
    }

    /// Parse one JSON-RPC 2.0 response or notification line from `codex app-server`.
    pub fn parse_line(line: &str) -> Vec<AdapterEvent> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            return Vec::new();
        };

        let mut events = Vec::new();

        // JSON-RPC error response
        if let Some(err) = v.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("codex app-server JSON-RPC error")
                .to_string();
            events.push(AdapterEvent::Failed(msg));
            return events;
        }

        // JSON-RPC notifications / server requests
        if let Some(method) = v.get("method").and_then(Value::as_str) {
            let params = v.get("params").unwrap_or(&Value::Null);
            match method {
                "approval/request" | "item/approval/request" | "exec/approval/request" => {
                    let summary = extract_approval_summary(params)
                        .unwrap_or_else(|| "Codex app-server awaiting approval".to_string());
                    events.push(AdapterEvent::ApprovalRequested { summary });
                }
                "thread/started" | "session/started" => {
                    if let Some(id) = params
                        .get("threadId")
                        .or_else(|| params.get("thread_id"))
                        .or_else(|| params.get("sessionId"))
                        .or_else(|| params.get("id"))
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                    {
                        events.push(AdapterEvent::SessionStarted(id.to_string()));
                    }
                }
                "item/agentMessage/delta" | "output/delta" | "turn/delta" => {
                    if let Some(text) = extract_text_field(params) {
                        events.push(AdapterEvent::OutputDelta(text));
                    }
                }
                "turn/completed" => {
                    let summary =
                        extract_text_field(params).unwrap_or_else(|| "turn completed".into());
                    events.push(AdapterEvent::Completed {
                        summary,
                        exit_code: 0,
                    });
                }
                "turn/failed" => {
                    let msg = params
                        .get("message")
                        .or_else(|| params.get("error"))
                        .and_then(Value::as_str)
                        .unwrap_or("turn failed")
                        .to_string();
                    events.push(AdapterEvent::Failed(msg));
                }
                _ => {}
            }
            return events;
        }

        // JSON-RPC result response
        if let Some(result) = v.get("result") {
            if let Some(id) = result
                .get("threadId")
                .or_else(|| result.get("thread_id"))
                .or_else(|| result.get("sessionId"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                events.push(AdapterEvent::SessionStarted(id.to_string()));
            }
            if result.get("status").and_then(Value::as_str) == Some("completed") {
                let summary = extract_text_field(result).unwrap_or_else(|| "turn completed".into());
                events.push(AdapterEvent::Completed {
                    summary,
                    exit_code: 0,
                });
            }
        }

        events
    }
}

impl AgentAdapter for CodexAppServerAdapter {
    fn name(&self) -> &'static str {
        "codex_app_server"
    }

    fn build_command(&self, req: &AdapterTurnRequest) -> RunnerResult<AdapterCommandSpec> {
        let mut args = vec!["app-server".to_string()];
        args.extend(self.extra_args.iter().cloned());
        let rpc_line = format!("{}\n", Self::build_turn_request_json(req, 1));

        Ok(AdapterCommandSpec {
            program: self.binary.clone(),
            args,
            workdir: req.workdir.clone(),
            env: req.env_overrides.clone(),
            stdin_payload: Some(rpc_line),
        })
    }

    fn run_turn<'a>(
        &'a self,
        req: &'a AdapterTurnRequest,
        event_tx: mpsc::Sender<AdapterEvent>,
    ) -> BoxFuture<'a, RunnerResult<AdapterTurnResult>> {
        Box::pin(async move {
            let spec = self.build_command(req)?;
            run_process_line_stream(spec, event_tx, Self::parse_line).await
        })
    }
}

// ---------------------------------------------------------------------------
// 3. ClaudePrintAdapter (`claude -p --output-format stream-json`, opt-in API key)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ClaudePrintAdapter {
    pub binary: String,
    /// When `true` (default), enforces that `ANTHROPIC_API_KEY` or an official
    /// Claude cloud-billing flag is present before launching headless `claude -p`.
    pub require_api_key: bool,
    pub extra_args: Vec<String>,
}

impl Default for ClaudePrintAdapter {
    fn default() -> Self {
        Self {
            binary: "claude".to_string(),
            require_api_key: true,
            extra_args: Vec::new(),
        }
    }
}

impl ClaudePrintAdapter {
    pub fn new(binary: impl Into<String>, require_api_key: bool) -> Self {
        Self {
            binary: binary.into(),
            require_api_key,
            extra_args: Vec::new(),
        }
    }

    /// Build command with an injectable environment lookup (for deterministic tests).
    pub fn build_command_with_env<F>(
        &self,
        req: &AdapterTurnRequest,
        env_lookup: F,
    ) -> RunnerResult<AdapterCommandSpec>
    where
        F: Fn(&str) -> Option<String>,
    {
        if self.require_api_key && !has_claude_api_billing(&req.env_overrides, env_lookup) {
            tracing::warn!(
                adapter = "claude_print",
                "blocked by ToS guardrail: missing ANTHROPIC_API_KEY or cloud billing flag"
            );
            return Err(RunnerError::TosBlocked(
                "ClaudePrintAdapter requires ANTHROPIC_API_KEY or a cloud-billing flag (CLAUDE_CODE_USE_BEDROCK/VERTEX/FOUNDRY)".into(),
            ));
        }

        let mut args = vec![
            "-p".to_string(),
            "--output-format".to_string(),
            "stream-json".to_string(),
            "--verbose".to_string(),
        ];
        if let Some(sid) = req.resume_session_id.as_deref().filter(|s| !s.is_empty()) {
            args.push("--resume".to_string());
            args.push(sid.to_string());
        }
        args.extend(self.extra_args.iter().cloned());
        args.push(req.prompt.clone());

        Ok(AdapterCommandSpec {
            program: self.binary.clone(),
            args,
            workdir: req.workdir.clone(),
            env: req.env_overrides.clone(),
            stdin_payload: None,
        })
    }

    /// Parse one JSONL line from `claude -p --output-format stream-json`.
    pub fn parse_line(line: &str) -> Vec<AdapterEvent> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            return Vec::new();
        };

        let mut events = Vec::new();
        let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
        let subtype = v.get("subtype").and_then(Value::as_str).unwrap_or("");

        match kind {
            "system" => {
                if let Some(sid) = v
                    .get("session_id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    events.push(AdapterEvent::SessionStarted(sid.to_string()));
                }
            }
            "assistant" => {
                if let Some(content) = v
                    .get("message")
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                {
                    for block in content {
                        if let Some(text) = block.get("text").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            events.push(AdapterEvent::OutputDelta(text.to_string()));
                        }
                    }
                } else if let Some(text) = extract_text_field(&v) {
                    events.push(AdapterEvent::OutputDelta(text));
                }
            }
            "content_block_delta" => {
                if let Some(text) = v
                    .get("delta")
                    .and_then(|d| d.get("text"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    events.push(AdapterEvent::OutputDelta(text.to_string()));
                }
            }
            "permission_request" => {
                let summary = extract_approval_summary(&v)
                    .unwrap_or_else(|| "Claude requested tool approval".to_string());
                events.push(AdapterEvent::ApprovalRequested { summary });
            }
            "result" => {
                let is_error = v.get("is_error").and_then(Value::as_bool).unwrap_or(false)
                    || subtype.contains("error");
                let summary = v
                    .get("result")
                    .and_then(Value::as_str)
                    .or_else(|| v.get("message").and_then(Value::as_str))
                    .unwrap_or("")
                    .to_string();
                if is_error {
                    events.push(AdapterEvent::Failed(if summary.is_empty() {
                        "claude print turn failed".into()
                    } else {
                        summary
                    }));
                } else {
                    events.push(AdapterEvent::Completed {
                        summary,
                        exit_code: 0,
                    });
                }
            }
            _ if subtype == "permission_request" => {
                let summary = extract_approval_summary(&v)
                    .unwrap_or_else(|| "Claude requested tool approval".to_string());
                events.push(AdapterEvent::ApprovalRequested { summary });
            }
            _ => {}
        }

        events
    }
}

impl AgentAdapter for ClaudePrintAdapter {
    fn name(&self) -> &'static str {
        "claude_print"
    }

    fn build_command(&self, req: &AdapterTurnRequest) -> RunnerResult<AdapterCommandSpec> {
        self.build_command_with_env(req, |k| std::env::var(k).ok())
    }

    fn run_turn<'a>(
        &'a self,
        req: &'a AdapterTurnRequest,
        event_tx: mpsc::Sender<AdapterEvent>,
    ) -> BoxFuture<'a, RunnerResult<AdapterTurnResult>> {
        Box::pin(async move {
            let spec = self.build_command(req)?;
            run_process_line_stream(spec, event_tx, Self::parse_line).await
        })
    }
}

fn has_claude_api_billing<F>(overrides: &[(String, String)], env_lookup: F) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    let lookup = |key: &str| -> Option<String> {
        overrides
            .iter()
            .rev()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
            .or_else(|| env_lookup(key))
    };

    if lookup("ANTHROPIC_API_KEY").is_some_and(|v| !v.trim().is_empty()) {
        return true;
    }
    for key in CLOUD_BILLING_FLAG_VARS {
        if lookup(key).is_some_and(|v| {
            let t = v.trim();
            t == "1" || t.eq_ignore_ascii_case("true")
        }) {
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// 4. MockAdapter (deterministic scripted adapter for tests)
// ---------------------------------------------------------------------------

/// One scripted turn executed by [`MockAdapter`].
#[derive(Clone, Debug)]
pub struct MockTurnScript {
    pub events: Vec<AdapterEvent>,
    pub event_delay_ms: u64,
}

impl MockTurnScript {
    pub fn from_events(events: Vec<AdapterEvent>) -> Self {
        Self {
            events,
            event_delay_ms: 0,
        }
    }

    pub fn with_delay(mut self, event_delay_ms: u64) -> Self {
        self.event_delay_ms = event_delay_ms;
        self
    }
}

/// Deterministic scripted adapter recording every [`AdapterTurnRequest`] for verification.
pub struct MockAdapter {
    scripts: Mutex<VecDeque<MockTurnScript>>,
    recorded: Mutex<Vec<AdapterTurnRequest>>,
    source: ApprovalSource,
}

impl MockAdapter {
    pub fn new(scripts: impl IntoIterator<Item = MockTurnScript>) -> Self {
        Self {
            scripts: Mutex::new(scripts.into_iter().collect()),
            recorded: Mutex::new(Vec::new()),
            source: ApprovalSource::HookExact,
        }
    }

    pub fn with_approval_source(mut self, source: ApprovalSource) -> Self {
        self.source = source;
        self
    }

    /// Push an additional scripted turn onto the queue.
    pub fn push_script(&self, script: MockTurnScript) {
        self.scripts.lock().unwrap().push_back(script);
    }

    /// Return all [`AdapterTurnRequest`]s received so far.
    pub fn recorded_requests(&self) -> Vec<AdapterTurnRequest> {
        self.recorded.lock().unwrap().clone()
    }
}

impl AgentAdapter for MockAdapter {
    fn name(&self) -> &'static str {
        "mock"
    }

    fn approval_source(&self) -> ApprovalSource {
        self.source
    }

    fn build_command(&self, req: &AdapterTurnRequest) -> RunnerResult<AdapterCommandSpec> {
        Ok(AdapterCommandSpec {
            program: "mock-agent".into(),
            args: vec![req.prompt.clone()],
            workdir: req.workdir.clone(),
            env: req.env_overrides.clone(),
            stdin_payload: None,
        })
    }

    fn run_turn<'a>(
        &'a self,
        req: &'a AdapterTurnRequest,
        event_tx: mpsc::Sender<AdapterEvent>,
    ) -> BoxFuture<'a, RunnerResult<AdapterTurnResult>> {
        self.recorded.lock().unwrap().push(req.clone());
        let script = self.scripts.lock().unwrap().pop_front();

        Box::pin(async move {
            let Some(script) = script else {
                return Err(RunnerError::Adapter(
                    "MockAdapter has no remaining scripted turns".into(),
                ));
            };

            let mut session_id = req.resume_session_id.clone();
            let mut summary = String::new();
            let mut exit_code = 0;
            let mut failure: Option<String> = None;

            for ev in script.events {
                if script.event_delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(script.event_delay_ms)).await;
                }
                match &ev {
                    AdapterEvent::SessionStarted(sid) => session_id = Some(sid.clone()),
                    AdapterEvent::OutputDelta(d) => {
                        if !summary.is_empty() {
                            summary.push('\n');
                        }
                        summary.push_str(d);
                    }
                    AdapterEvent::Completed {
                        summary: s,
                        exit_code: code,
                    } => {
                        if !s.is_empty() {
                            summary = s.clone();
                        }
                        exit_code = *code;
                    }
                    AdapterEvent::Failed(msg) => {
                        failure = Some(msg.clone());
                    }
                    AdapterEvent::ApprovalRequested { .. } => {}
                }
                let _ = event_tx.send(ev).await;
            }

            if let Some(msg) = failure {
                return Err(RunnerError::Adapter(msg));
            }

            Ok(AdapterTurnResult {
                session_id,
                summary,
                exit_code,
            })
        })
    }
}

// ---------------------------------------------------------------------------
// Shared Subprocess Runner & JSON Extraction Helpers
// ---------------------------------------------------------------------------

async fn run_process_line_stream<F>(
    spec: AdapterCommandSpec,
    event_tx: mpsc::Sender<AdapterEvent>,
    parser: F,
) -> RunnerResult<AdapterTurnResult>
where
    F: Fn(&str) -> Vec<AdapterEvent> + Send + 'static,
{
    tokio::task::spawn_blocking(move || {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .current_dir(&spec.workdir)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        if spec.stdin_payload.is_some() {
            cmd.stdin(Stdio::piped());
        } else {
            cmd.stdin(Stdio::null());
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }

        let started = Instant::now();
        let mut child = match cmd.spawn() {
            Ok(child) => {
                tracing::info!(
                    program = %spec.program,
                    pid = child.id(),
                    workdir = %spec.workdir.display(),
                    "spawned adapter process"
                );
                child
            }
            Err(e) => {
                tracing::warn!(
                    program = %spec.program,
                    workdir = %spec.workdir.display(),
                    error = %e,
                    "failed to spawn adapter process"
                );
                return Err(RunnerError::Adapter(format!(
                    "failed to spawn {}: {e}",
                    spec.program
                )));
            }
        };

        if let Some(payload) = spec.stdin_payload
            && let Some(mut stdin) = child.stdin.take()
        {
            stdin
                .write_all(payload.as_bytes())
                .and_then(|_| stdin.flush())
                .map_err(|e| RunnerError::Adapter(format!("failed writing stdin: {e}")))?;
        }

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| RunnerError::Adapter("child stdout not captured".into()))?;

        let mut session_id: Option<String> = None;
        let mut last_summary = String::new();
        let mut saw_terminal = false;
        let mut failure_msg: Option<String> = None;

        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let line = line.map_err(|e| RunnerError::Adapter(format!("stdout read error: {e}")))?;
            for ev in parser(&line) {
                match &ev {
                    AdapterEvent::SessionStarted(sid) => session_id = Some(sid.clone()),
                    AdapterEvent::OutputDelta(d) => {
                        if !last_summary.is_empty() {
                            last_summary.push('\n');
                        }
                        last_summary.push_str(d);
                    }
                    AdapterEvent::Completed { summary, .. } => {
                        if !summary.is_empty() {
                            last_summary = summary.clone();
                        }
                        saw_terminal = true;
                    }
                    AdapterEvent::Failed(msg) => {
                        failure_msg = Some(msg.clone());
                        saw_terminal = true;
                    }
                    AdapterEvent::ApprovalRequested { .. } => {}
                }
                let _ = event_tx.blocking_send(ev);
            }
        }

        let status = child
            .wait()
            .map_err(|e| RunnerError::Adapter(format!("wait failed: {e}")))?;
        let exit_code = status.code().unwrap_or(-1);
        let duration_secs = started.elapsed().as_secs_f64();

        if let Some(msg) = failure_msg {
            tracing::warn!(
                program = %spec.program,
                exit_code,
                duration_secs,
                error = %msg,
                "adapter process reported turn failure"
            );
            return Err(RunnerError::Adapter(msg));
        }
        if !status.success() {
            let msg = format!("{} exited with code {exit_code}", spec.program);
            tracing::warn!(
                program = %spec.program,
                exit_code,
                duration_secs,
                "adapter process exited with non-zero status"
            );
            if !saw_terminal {
                let _ = event_tx.blocking_send(AdapterEvent::Failed(msg.clone()));
            }
            return Err(RunnerError::Adapter(msg));
        }

        tracing::info!(
            program = %spec.program,
            exit_code,
            duration_secs,
            has_session_id = session_id.is_some(),
            "adapter process exited"
        );

        if !saw_terminal {
            let _ = event_tx.blocking_send(AdapterEvent::Completed {
                summary: last_summary.clone(),
                exit_code,
            });
        }

        Ok(AdapterTurnResult {
            session_id,
            summary: last_summary,
            exit_code,
        })
    })
    .await
    .map_err(|e| RunnerError::Adapter(format!("adapter task join error: {e}")))?
}

fn extract_text_field(v: &Value) -> Option<String> {
    for key in ["text", "delta", "summary", "message", "content"] {
        if let Some(s) = v.get(key).and_then(Value::as_str)
            && !s.is_empty()
        {
            return Some(s.to_string());
        }
    }
    None
}

fn extract_approval_summary(v: &Value) -> Option<String> {
    let tool = v
        .get("tool")
        .or_else(|| v.get("tool_name"))
        .and_then(Value::as_str)
        .map(str::trim);
    let detail = v
        .get("command")
        .or_else(|| v.get("summary"))
        .or_else(|| v.get("reason"))
        .or_else(|| v.get("message"))
        .and_then(Value::as_str)
        .map(normalize_single_line)
        .filter(|s| !s.is_empty());

    match (tool, detail) {
        (Some(t), Some(d)) if !t.is_empty() => Some(format!("{t}: {d}")),
        (Some(t), None) if !t.is_empty() => Some(format!("Approve {t}")),
        (_, Some(d)) => Some(d),
        _ => None,
    }
}
