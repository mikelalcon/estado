//! `estado hook <claude|codex|antigravity> <event>`:
//! fast, silent, never-failing HTTP hook glue for AI coding agents.
//!
//! Supported events:
//! - `session-start`: resumes an already-joined conversation (or auto-joins if `ESTADO_AUTO_JOIN=1`).
//! - `permission-request`: (Claude Code / Codex) immediately reports `awaiting_approval` telemetry
//!   so the owner sees a pulsing amber indicator + `Needs You` blocking alert.
//! - `pre-tool-use`: (Antigravity) watches `run_command` (with `BypassSandbox: true`) and
//!   `ask_question` via a 2.5s detached check against `transcriptPath` to detect console approval
//!   prompts with zero false positives on long-running approved commands.
//! - `post-tool-use` / `prompt` / `stop`: fast O(1) marker-file check that clears any active
//!   `awaiting_approval` alert back to `active` / `listening` as soon as the agent resumes.
//! - `prompt` + `stop`: records a per-turn `<latest_seq> <git_turn_fingerprint>` baseline on
//!   `prompt`, and on `stop` nudges once per turn if repo files changed without any Estado event.

use crate::session::{
    AgentSessionFile, EnrollParams, GlobalOpts, ResolvedProject, enroll_agent_session,
    find_agent_session, resolve_project,
};
use estado_core::domain::{Project, Question, QuestionState, Task, TaskStatus};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::str::FromStr;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookAgent {
    Claude,
    Codex,
    Antigravity,
}

impl HookAgent {
    fn tool_slug(self) -> &'static str {
        match self {
            HookAgent::Claude => "claude",
            HookAgent::Codex => "codex",
            HookAgent::Antigravity => "agy",
        }
    }

    fn delivery_mode(self) -> &'static str {
        match self {
            HookAgent::Claude | HookAgent::Antigravity => "push",
            HookAgent::Codex => "pull_only",
        }
    }
}

impl FromStr for HookAgent {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "claude" => Ok(HookAgent::Claude),
            "codex" => Ok(HookAgent::Codex),
            "antigravity" | "agy" => Ok(HookAgent::Antigravity),
            other => Err(format!("unknown hook agent {other:?}")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookEvent {
    SessionStart,
    PermissionRequest,
    PreToolUse,
    Prompt,
    PostToolUse,
    Stop,
    ApprovalWatchdog,
}

impl FromStr for HookEvent {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "session-start" => Ok(HookEvent::SessionStart),
            "permission-request" => Ok(HookEvent::PermissionRequest),
            "pre-tool-use" => Ok(HookEvent::PreToolUse),
            "prompt" => Ok(HookEvent::Prompt),
            "post-tool-use" => Ok(HookEvent::PostToolUse),
            "stop" => Ok(HookEvent::Stop),
            "approval-watchdog" => Ok(HookEvent::ApprovalWatchdog),
            other => Err(format!("unknown hook event {other:?}")),
        }
    }
}

#[derive(Clone, Debug)]
struct HookInput {
    session_id: Option<String>,
    cwd: PathBuf,
    is_subagent: bool,
    transcript_path: Option<PathBuf>,
    raw_json: Value,
}

fn first_str(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
}

fn is_subagent_worktree(cwd: &Path) -> bool {
    let comps: Vec<_> = cwd
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    comps
        .windows(3)
        .any(|w| w[0] == "worktrees" && w[2].starts_with("subagent-"))
}

fn is_subagent_payload(v: &Value, cwd: &Path) -> bool {
    v.get("isSubagent").and_then(Value::as_bool) == Some(true)
        || v.get("is_subagent").and_then(Value::as_bool) == Some(true)
        || first_str(
            v,
            &[
                "parentConversationId",
                "parent_conversation_id",
                "parentSessionId",
                "parent_session_id",
                "subagentId",
                "subagent_id",
                "agentRole",
                "agent_role",
            ],
        )
        .is_some()
        || is_subagent_worktree(cwd)
        || std::env::var("ESTADO_SUBAGENT")
            .ok()
            .is_some_and(|s| !s.is_empty() && s != "0")
}

fn extract_cwd(v: &Value, fallback_cwd: &Path) -> PathBuf {
    if let Some(s) = first_str(
        v,
        &[
            "cwd",
            "workspace",
            "workingDirectory",
            "workspacePath",
            "workspace_path",
            "workspaceRoot",
            "workspace_root",
        ],
    ) {
        return PathBuf::from(s);
    }
    for key in [
        "workspacePaths",
        "workspace_paths",
        "workspaceRoots",
        "workspace_roots",
        "workspaces",
    ] {
        if let Some(first) = v
            .get(key)
            .and_then(Value::as_array)
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return PathBuf::from(first);
        }
    }
    fallback_cwd.to_path_buf()
}

fn parse_input(raw: &str, fallback_cwd: &Path) -> HookInput {
    let v: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
    let cwd = extract_cwd(&v, fallback_cwd);
    let is_subagent = is_subagent_payload(&v, &cwd);
    let transcript_path = first_str(&v, &["transcriptPath", "transcript_path"]).map(PathBuf::from);
    HookInput {
        session_id: first_str(
            &v,
            &[
                "session_id",
                "sessionId",
                "conversation_id",
                "conversationId",
            ],
        ),
        cwd,
        is_subagent,
        transcript_path,
        raw_json: v,
    }
}

fn session_start_json(agent: HookAgent, context: &str) -> String {
    let v = match agent {
        HookAgent::Claude | HookAgent::Codex => json!({
            "hookSpecificOutput": {
                "hookEventName": "SessionStart",
                "additionalContext": context,
            }
        }),
        HookAgent::Antigravity => json!({
            "injectSteps": [{"systemMessage": {"systemMessage": context}}]
        }),
    };
    v.to_string()
}

const STOP_NUDGE_REASON: &str = "You edited repository files this turn without updating Estado. Log your status with `estado progress`, `estado checkpoint`, or `estado done` (and `estado ask` for open questions) before finishing.";

fn stop_nudge_json(agent: HookAgent, reason: &str) -> String {
    let v = match agent {
        HookAgent::Claude | HookAgent::Codex => json!({
            "decision": "block",
            "reason": reason,
        }),
        HookAgent::Antigravity => json!({
            "decision": "continue",
            "reason": reason,
        }),
    };
    v.to_string()
}

fn is_stop_continuing(v: &Value) -> bool {
    v.get("stop_hook_active").and_then(Value::as_bool) == Some(true)
        || v.get("continuationActive").and_then(Value::as_bool) == Some(true)
        || v.get("continuation_active").and_then(Value::as_bool) == Some(true)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct TurnBaseline {
    seq: i64,
    fingerprint: String,
    nudged: bool,
}

impl TurnBaseline {
    fn parse(raw: &str) -> Option<Self> {
        let mut parts = raw.split_whitespace();
        let seq: i64 = parts.next()?.parse().ok()?;
        let fingerprint = parts.next()?.to_string();
        let nudged = parts.next() == Some("nudged");
        Some(Self {
            seq,
            fingerprint,
            nudged,
        })
    }

    fn to_line(&self) -> String {
        if self.nudged {
            format!("{} {} nudged\n", self.seq, self.fingerprint)
        } else {
            format!("{} {}\n", self.seq, self.fingerprint)
        }
    }
}

fn turn_baseline_path(session_path: &Path) -> PathBuf {
    let mut p = session_path.as_os_str().to_os_string();
    p.push(".turn");
    PathBuf::from(p)
}

fn fetch_latest_event_seq(resolved: &ResolvedProject, sess: &AgentSessionFile) -> Option<i64> {
    let path = format!(
        "/v1/projects/{}/events?limit=1&order=desc",
        resolved.project_id
    );
    let (_, val) =
        match resolved
            .server
            .client
            .request_json("GET", &path, Some(&sess.agent_token), None, None)
        {
            Ok(res) => res,
            Err(err) => {
                tracing::warn!(
                    project_id = %resolved.project_id,
                    error = %err,
                    "hook failed to fetch latest event seq"
                );
                return None;
            }
        };
    let arr = val.as_array()?;
    match arr.first() {
        Some(ev) => ev.get("seq").and_then(Value::as_i64),
        None => Some(0),
    }
}

fn record_turn_baseline(session_path: &Path, cwd: &Path, latest_seq: impl FnOnce() -> Option<i64>) {
    let turn_path = turn_baseline_path(session_path);
    match estado_core::git::turn_fingerprint(cwd) {
        Some(fingerprint) => {
            let seq = latest_seq().unwrap_or(0);
            let baseline = TurnBaseline {
                seq,
                fingerprint,
                nudged: false,
            };
            let _ = fs::write(turn_path, baseline.to_line());
        }
        None => {
            let _ = fs::remove_file(turn_path);
        }
    }
}

fn maybe_stop_nudge(
    agent: HookAgent,
    session_path: &Path,
    cwd: &Path,
    continuing: bool,
    latest_seq: impl FnOnce() -> Option<i64>,
) -> Option<String> {
    if continuing {
        return None;
    }
    let turn_path = turn_baseline_path(session_path);
    let raw = fs::read_to_string(&turn_path).ok()?;
    let mut baseline = TurnBaseline::parse(&raw)?;
    if baseline.nudged {
        return None;
    }
    let now_fp = estado_core::git::turn_fingerprint(cwd)?;
    if now_fp == baseline.fingerprint {
        return None;
    }
    let now_seq = latest_seq()?;
    if now_seq > baseline.seq {
        return None;
    }
    baseline.nudged = true;
    let _ = fs::write(&turn_path, baseline.to_line());
    Some(stop_nudge_json(agent, STOP_NUDGE_REASON))
}

/// Collapse all whitespace (including newlines) to single spaces and cap at `max_chars`,
/// ending with `…` when cut.
pub(crate) fn truncate_summary(raw: &str, max_chars: usize) -> String {
    let clean: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if clean.chars().count() <= max_chars {
        clean
    } else {
        let mut out: String = clean.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

fn extract_approval_summary(v: &Value) -> String {
    // Claude Code / Codex PermissionRequest shapes:
    // { "tool_name": "Bash", "tool_input": { "command": "..." }, "message": "..." }
    // Antigravity PreToolUse shape:
    // { "toolCall": { "name": "run_command", "args": { "CommandLine": "...", "toolSummary": "..." } } }
    let tool_name = first_str(v, &["tool_name", "toolName"])
        .or_else(|| {
            v.pointer("/toolCall/name")
                .and_then(Value::as_str)
                .map(String::from)
        })
        .unwrap_or_else(|| "tool".to_string());

    let detail = v
        .pointer("/tool_input/command")
        .or_else(|| v.pointer("/tool_input/cmd"))
        .or_else(|| v.pointer("/tool_input/file_path"))
        .or_else(|| v.pointer("/tool_input/path"))
        .or_else(|| v.pointer("/toolCall/args/toolSummary"))
        .or_else(|| v.pointer("/toolCall/args/CommandLine"))
        .or_else(|| v.pointer("/toolCall/args/command"))
        .or_else(|| v.get("message"))
        .or_else(|| v.get("reason"))
        .or_else(|| v.get("description"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match detail {
        Some(d) => truncate_summary(&format!("Approval needed ({tool_name}): {d}"), 160),
        None => truncate_summary(
            &format!("Waiting for {tool_name} permission approval in terminal"),
            160,
        ),
    }
}

fn awaiting_marker_path(session_path: &Path) -> PathBuf {
    let mut p = session_path.as_os_str().to_os_string();
    p.push(".awaiting_approval");
    PathBuf::from(p)
}

fn pending_tool_marker_path(session_path: &Path, tool_id: &str) -> PathBuf {
    let safe_id: String = tool_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    let suffix = if safe_id.is_empty() {
        "pending".to_string()
    } else {
        safe_id
    };
    let mut p = session_path.as_os_str().to_os_string();
    p.push(format!(".pending.{suffix}"));
    PathBuf::from(p)
}

fn clear_all_pending_markers(session_path: &Path) {
    let Some(parent) = session_path.parent() else {
        return;
    };
    let Some(base) = session_path.file_name().and_then(|s| s.to_str()) else {
        return;
    };
    let prefix = format!("{base}.pending.");
    if let Ok(rd) = fs::read_dir(parent) {
        for entry in rd.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && name.starts_with(&prefix)
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
}

fn send_telemetry(
    resolved: &ResolvedProject,
    sess: &AgentSessionFile,
    presence_state: &str,
    approval_summary: Option<&str>,
    approval_source: Option<&str>,
) {
    let mut payload = json!({
        "presence_state": presence_state,
        "delivery_mode": sess.delivery_mode.as_str(),
    });
    if let Some(summary) = approval_summary {
        payload["approval_summary"] = json!(summary);
    }
    if let Some(source) = approval_source {
        payload["approval_source"] = json!(source);
    }
    let path = format!("/v1/projects/{}/agents/me/telemetry", resolved.project_id);
    match resolved.server.client.request_json(
        "PUT",
        &path,
        Some(&sess.agent_token),
        Some(&payload),
        None,
    ) {
        Ok(_) => {
            tracing::debug!(
                project_id = %resolved.project_id,
                handle = %sess.handle,
                presence_state,
                approval_source,
                "hook updated agent telemetry"
            );
        }
        Err(err) => {
            tracing::warn!(
                project_id = %resolved.project_id,
                handle = %sess.handle,
                presence_state,
                error = %err,
                "hook telemetry update failed"
            );
        }
    }
}

fn mark_awaiting_approval(
    resolved: &ResolvedProject,
    session_path: &Path,
    sess: &AgentSessionFile,
    summary: &str,
    source: &str,
) {
    let _ = fs::write(awaiting_marker_path(session_path), summary.as_bytes());
    send_telemetry(
        resolved,
        sess,
        "awaiting_approval",
        Some(summary),
        Some(source),
    );
}

fn clear_awaiting_if_needed(
    resolved: &ResolvedProject,
    session_path: &Path,
    sess: &AgentSessionFile,
    next_state: &str,
) {
    clear_all_pending_markers(session_path);
    let marker = awaiting_marker_path(session_path);
    if !marker.exists() {
        return;
    }
    let _ = fs::remove_file(&marker);
    send_telemetry(resolved, sess, next_state, None, None);
}

fn last_transcript_step_is_planner_response(transcript_path: &Path) -> bool {
    let Ok(raw) = fs::read_to_string(transcript_path) else {
        return false;
    };
    let Some(last_line) = raw.lines().rev().find(|l| !l.trim().is_empty()) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<Value>(last_line) else {
        return false;
    };
    matches!(
        v.get("type").and_then(Value::as_str),
        Some("PLANNER_RESPONSE")
    )
}

fn handle_antigravity_pre_tool_use(input: &HookInput, opts: &GlobalOpts) {
    let tool_name = input
        .raw_json
        .pointer("/toolCall/name")
        .and_then(Value::as_str)
        .unwrap_or("");
    let bypass_sandbox = input
        .raw_json
        .pointer("/toolCall/args/BypassSandbox")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let is_ask = tool_name == "ask_question";
    let is_unsandboxed_cmd = tool_name == "run_command" && bypass_sandbox;
    if !is_ask && !is_unsandboxed_cmd {
        return;
    }

    let Ok(resolved) = resolve_project(opts) else {
        return;
    };
    let Ok(Some((session_path, sess))) = find_agent_session(&resolved, opts, None) else {
        return;
    };

    let summary = if is_ask {
        "Agent asked a question and is waiting for your input in console".to_string()
    } else {
        extract_approval_summary(&input.raw_json)
    };

    if is_ask {
        tracing::debug!(
            agent = "agy",
            event = "pre-tool-use",
            project_id = %resolved.project_id,
            decision = "approval_sent",
            "hook handled"
        );
        mark_awaiting_approval(
            &resolved,
            &session_path,
            &sess,
            &summary,
            "antigravity_ask_question",
        );
        return;
    }

    // For `run_command` with `BypassSandbox: true`, Antigravity only keeps `PreToolUse ->
    // PostToolUse` open longer than `WaitMsBeforeAsync` when it is genuinely blocked waiting for
    // human permission approval (an auto-approved command either finishes or backgrounds into an
    // async task at `WaitMsBeforeAsync`, firing `PostToolUse` immediately). Waiting
    // `WaitMsBeforeAsync + 2.5s` guarantees zero false positives on auto-approved commands.
    let wait_ms = input
        .raw_json
        .pointer("/toolCall/args/WaitMsBeforeAsync")
        .and_then(Value::as_u64)
        .unwrap_or(10_000)
        .clamp(500, 15_000);
    let watchdog_delay_ms = wait_ms.saturating_add(2_500);
    let tool_id = input
        .raw_json
        .pointer("/toolCall/id")
        .and_then(Value::as_str)
        .unwrap_or("cmd");
    let marker = pending_tool_marker_path(&session_path, tool_id);
    if fs::write(&marker, summary.as_bytes()).is_err() {
        return;
    }

    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let delay_arg = watchdog_delay_ms.to_string();
    let mut cmd = Command::new(exe);
    cmd.args([
        "hook",
        "antigravity",
        "approval-watchdog",
        &input.cwd.display().to_string(),
        input.session_id.as_deref().unwrap_or(""),
        &marker.display().to_string(),
        &input
            .transcript_path
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_default(),
        &summary,
        &delay_arg,
    ]);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let _ = cmd.spawn();
    tracing::debug!(
        agent = "agy",
        event = "pre-tool-use",
        project_id = %resolved.project_id,
        decision = "watchdog_spawned",
        watchdog_delay_ms,
        "hook handled"
    );
}

fn handle_approval_watchdog(extra: &[String]) {
    if extra.len() < 5 {
        return;
    }
    let cwd = PathBuf::from(&extra[0]);
    let session_id = (!extra[1].is_empty()).then(|| extra[1].clone());
    let marker = PathBuf::from(&extra[2]);
    let transcript = (!extra[3].is_empty()).then(|| PathBuf::from(&extra[3]));
    let summary = &extra[4];
    let delay_ms = extra
        .get(5)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(12_500)
        .clamp(2_500, 20_000);

    std::thread::sleep(Duration::from_millis(delay_ms));

    // If PostToolUse or Stop already cleared the marker, the command wasn't blocked.
    if !marker.exists() {
        return;
    }

    // If a transcript path was provided and Antigravity already advanced past PLANNER_RESPONSE
    // into a RUNNING tool step, the command was auto-approved and is actively running.
    if let Some(ref tp) = transcript
        && tp.is_file()
        && !last_transcript_step_is_planner_response(tp)
    {
        let _ = fs::remove_file(&marker);
        return;
    }

    let opts = GlobalOpts {
        dir: Some(cwd),
        server: None,
        project: None,
        actor: None,
        session: session_id,
        as_human: false,
        auto_join: false,
    };
    let Ok(resolved) = resolve_project(&opts) else {
        return;
    };
    let Ok(Some((session_path, sess))) = find_agent_session(&resolved, &opts, None) else {
        return;
    };
    // Re-check marker right before emitting to avoid races.
    if !marker.exists() {
        return;
    }
    mark_awaiting_approval(
        &resolved,
        &session_path,
        &sess,
        summary,
        "antigravity_permission_prompt",
    );

    // Keep watching the transcript so that the instant the human approves and Antigravity
    // advances past PLANNER_RESPONSE into executing the command, we clear `awaiting_approval`
    // within ~0.5s instead of waiting for a long-running command to finish PostToolUse.
    if let Some(ref tp) = transcript
        && tp.is_file()
    {
        let awaiting_marker = awaiting_marker_path(&session_path);
        for _ in 0..600 {
            std::thread::sleep(Duration::from_millis(500));
            if !awaiting_marker.exists() {
                return;
            }
            if !last_transcript_step_is_planner_response(tp) {
                clear_awaiting_if_needed(&resolved, &session_path, &sess, "active");
                return;
            }
        }
    }
}

#[derive(Deserialize)]
struct OverviewSummaryWire {
    #[allow(dead_code)]
    project: Project,
    tasks: Vec<Task>,
}

/// Run a hook invocation. Always returns silently (never exits non-zero) so hooks never
/// disrupt an interactive agent session if the server is offline or the folder isn't tracked.
pub fn run_hook(agent_raw: &str, event_raw: &str, extra: &[String]) {
    let Ok(agent) = HookAgent::from_str(agent_raw) else {
        return;
    };
    let Ok(event) = HookEvent::from_str(event_raw) else {
        return;
    };

    if event == HookEvent::ApprovalWatchdog {
        handle_approval_watchdog(extra);
        return;
    }

    let mut stdin_buf = String::new();
    let _ = std::io::stdin().read_to_string(&mut stdin_buf);
    let fallback_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let input = parse_input(&stdin_buf, &fallback_cwd);
    if input.is_subagent {
        tracing::debug!(
            agent = agent.tool_slug(),
            event = event_raw,
            decision = "skip",
            reason = "subagent",
            "hook invocation"
        );
        return;
    }

    let opts = GlobalOpts {
        dir: Some(input.cwd.clone()),
        server: None,
        project: None,
        actor: None,
        session: input.session_id.clone(),
        as_human: false,
        auto_join: false,
    };

    match event {
        HookEvent::PermissionRequest => {
            let Ok(resolved) = resolve_project(&opts) else {
                tracing::debug!(
                    agent = agent.tool_slug(),
                    event = event_raw,
                    decision = "skip",
                    reason = "no_project",
                    "hook invocation"
                );
                return;
            };
            let Ok(Some((session_path, sess))) = find_agent_session(&resolved, &opts, None) else {
                tracing::debug!(
                    agent = agent.tool_slug(),
                    event = event_raw,
                    project_id = %resolved.project_id,
                    decision = "skip",
                    reason = "no_session",
                    "hook invocation"
                );
                return;
            };
            let summary = extract_approval_summary(&input.raw_json);
            tracing::debug!(
                agent = agent.tool_slug(),
                event = event_raw,
                project_id = %resolved.project_id,
                handle = %sess.handle,
                decision = "approval_sent",
                "hook invocation"
            );
            mark_awaiting_approval(
                &resolved,
                &session_path,
                &sess,
                &summary,
                &format!("{}_permission_request", agent.tool_slug()),
            );
            return;
        }
        HookEvent::PreToolUse => {
            if agent == HookAgent::Antigravity {
                handle_antigravity_pre_tool_use(&input, &opts);
            }
            return;
        }
        HookEvent::PostToolUse => {
            let Ok(resolved) = resolve_project(&opts) else {
                return;
            };
            let Ok(Some((session_path, sess))) = find_agent_session(&resolved, &opts, None) else {
                return;
            };
            clear_awaiting_if_needed(&resolved, &session_path, &sess, "active");
            tracing::debug!(
                agent = agent.tool_slug(),
                event = event_raw,
                project_id = %resolved.project_id,
                decision = "skip",
                "hook post-tool-use processed"
            );
            return;
        }
        HookEvent::Prompt => {
            let Ok(resolved) = resolve_project(&opts) else {
                return;
            };
            let Ok(Some((session_path, sess))) = find_agent_session(&resolved, &opts, None) else {
                return;
            };
            clear_awaiting_if_needed(&resolved, &session_path, &sess, "active");
            record_turn_baseline(&session_path, &input.cwd, || {
                fetch_latest_event_seq(&resolved, &sess)
            });
            tracing::debug!(
                agent = agent.tool_slug(),
                event = event_raw,
                project_id = %resolved.project_id,
                decision = "baseline_recorded",
                "hook invocation"
            );
            return;
        }
        HookEvent::Stop => {
            let Ok(resolved) = resolve_project(&opts) else {
                return;
            };
            let Ok(Some((session_path, sess))) = find_agent_session(&resolved, &opts, None) else {
                return;
            };
            let next_state = if agent == HookAgent::Codex {
                "pull_only"
            } else {
                "listening"
            };
            clear_awaiting_if_needed(&resolved, &session_path, &sess, next_state);
            if let Some(out) = maybe_stop_nudge(
                agent,
                &session_path,
                &input.cwd,
                is_stop_continuing(&input.raw_json),
                || fetch_latest_event_seq(&resolved, &sess),
            ) {
                tracing::debug!(
                    agent = agent.tool_slug(),
                    event = event_raw,
                    project_id = %resolved.project_id,
                    handle = %sess.handle,
                    decision = "nudge",
                    "hook invocation"
                );
                println!("{out}");
            } else {
                tracing::debug!(
                    agent = agent.tool_slug(),
                    event = event_raw,
                    project_id = %resolved.project_id,
                    handle = %sess.handle,
                    decision = "skip",
                    "hook invocation"
                );
            }
            return;
        }
        HookEvent::SessionStart => {}
        HookEvent::ApprovalWatchdog => return,
    }

    let debug = std::env::var("ESTADO_HOOK_DEBUG")
        .ok()
        .is_some_and(|v| !v.is_empty() && v != "0");

    let resolved = match resolve_project(&opts) {
        Ok(r) => r,
        Err(e) => {
            if debug {
                eprintln!("[estado hook] resolve_project failed: {}", e.message);
            }
            return;
        }
    };

    let auto_join_enabled = std::env::var("ESTADO_AUTO_JOIN")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    // Opt-in by default: resume an already-joined conversation session, or auto-enroll
    // ONLY when ESTADO_AUTO_JOIN=1 is explicitly set.
    let session = match find_agent_session(&resolved, &opts, None) {
        Ok(Some((_, sess))) => sess,
        Ok(None) if auto_join_enabled => match enroll_agent_session(
            &resolved,
            &opts,
            EnrollParams {
                tool: Some(agent.tool_slug().to_string()),
                slug: None,
                role: "worker".to_string(),
                pool: "owner_pool".to_string(),
                delivery: Some(agent.delivery_mode().to_string()),
                max_concurrent: 1,
            },
        ) {
            Ok((_, sess, _)) => sess,
            Err(e) => {
                if debug {
                    eprintln!("[estado hook] enroll_agent_session failed: {}", e.message);
                }
                return;
            }
        },
        Ok(None) => return,
        Err(e) => {
            if debug {
                eprintln!("[estado hook] find_agent_session failed: {}", e.message);
            }
            return;
        }
    };

    // Fetch lightweight task + question counts for the injected context.
    let (done_count, total_count, in_progress_codes) = match resolved.server.client.request_json(
        "GET",
        &format!("/v1/projects/{}/overview", resolved.project_id),
        Some(&session.agent_token),
        None,
        None,
    ) {
        Ok((_, val)) => match serde_json::from_value::<OverviewSummaryWire>(val) {
            Ok(ov) => {
                let total = ov.tasks.len();
                let done = ov
                    .tasks
                    .iter()
                    .filter(|t| t.status == TaskStatus::Done)
                    .count();
                let active: Vec<String> = ov
                    .tasks
                    .iter()
                    .filter(|t| t.status == TaskStatus::InProgress)
                    .take(5)
                    .map(|t| format!("{} ({})", t.code, t.title))
                    .collect();
                (done, total, active)
            }
            Err(err) => {
                tracing::warn!(
                    project_id = %resolved.project_id,
                    error = %err,
                    "hook session-start failed to parse overview response"
                );
                (0, 0, Vec::new())
            }
        },
        Err(err) => {
            tracing::warn!(
                project_id = %resolved.project_id,
                error = %err,
                "hook session-start overview request failed"
            );
            (0, 0, Vec::new())
        }
    };

    let open_q_count = match resolved.server.client.request_json(
        "GET",
        &format!("/v1/projects/{}/questions?state=open", resolved.project_id),
        Some(&session.agent_token),
        None,
        None,
    ) {
        Ok((_, val)) => serde_json::from_value::<Vec<Question>>(val)
            .map(|qs| {
                qs.into_iter()
                    .filter(|q| q.state == QuestionState::Open)
                    .count()
            })
            .unwrap_or(0),
        Err(err) => {
            tracing::warn!(
                project_id = %resolved.project_id,
                error = %err,
                "hook session-start open questions request failed"
            );
            0
        }
    };

    tracing::debug!(
        agent = agent.tool_slug(),
        event = event_raw,
        project_id = %resolved.project_id,
        handle = %session.handle,
        decision = "context_injected",
        done_count,
        total_count,
        open_q_count,
        "hook invocation"
    );

    let mut lines = vec![format!(
        "Estado project '{}' ({done_count}/{total_count} tasks done, {open_q_count} open questions). Connected as @{}.",
        resolved.name, session.handle
    )];
    if !in_progress_codes.is_empty() {
        lines.push(format!("In progress: {}.", in_progress_codes.join("; ")));
    }
    match agent {
        HookAgent::Antigravity | HookAgent::Claude => {
            lines.push(format!(
                "Keep `estado wait --as {}` running in the background (main session only, never in subagents) so replies and dispatches wake you.",
                session.handle
            ));
        }
        HookAgent::Codex => {
            lines.push(format!(
                "Use `estado next --as {}` to pull work and `estado progress` / `checkpoint` / `done` to keep state current.",
                session.handle
            ));
        }
    }

    println!("{}", session_start_json(agent, &lines.join("\n")));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subagent_payload_is_detected_and_ignored() {
        let cwd = Path::new("/tmp/repo");
        let a = parse_input(r#"{"isSubagent":true,"cwd":"/tmp/repo"}"#, cwd);
        assert!(a.is_subagent);
        let b = parse_input(
            r#"{"conversationId":"c1","parentConversationId":"p1"}"#,
            cwd,
        );
        assert!(b.is_subagent);
        let c = parse_input(r#"{"conversationId":"c2","cwd":"/tmp/repo"}"#, cwd);
        assert!(!c.is_subagent);
        assert_eq!(c.session_id.as_deref(), Some("c2"));
    }

    #[test]
    fn session_start_json_matches_each_tool_schema() {
        let claude: Value =
            serde_json::from_str(&session_start_json(HookAgent::Claude, "hello")).unwrap();
        assert_eq!(
            claude["hookSpecificOutput"]["hookEventName"],
            "SessionStart"
        );
        assert_eq!(claude["hookSpecificOutput"]["additionalContext"], "hello");

        let agy: Value =
            serde_json::from_str(&session_start_json(HookAgent::Antigravity, "hello")).unwrap();
        assert_eq!(
            agy["injectSteps"][0]["systemMessage"]["systemMessage"],
            "hello"
        );
    }

    #[test]
    fn extracts_concise_approval_summary_for_claude_codex_and_antigravity() {
        let claude = json!({
            "tool_name": "Bash",
            "tool_input": { "command": "git push origin v2" }
        });
        assert_eq!(
            extract_approval_summary(&claude),
            "Approval needed (Bash): git push origin v2"
        );

        let agy = json!({
            "toolCall": {
                "name": "run_command",
                "args": {
                    "CommandLine": "cargo test --workspace",
                    "toolSummary": "Run full workspace tests"
                }
            }
        });
        assert_eq!(
            extract_approval_summary(&agy),
            "Approval needed (run_command): Run full workspace tests"
        );
    }

    #[test]
    fn turn_baseline_roundtrips_and_stop_nudge_schemas_match_each_tool() {
        let b = TurnBaseline {
            seq: 42,
            fingerprint: "abc1234-0123456789abcdef".into(),
            nudged: false,
        };
        assert_eq!(TurnBaseline::parse(&b.to_line()), Some(b.clone()));
        let nudged = TurnBaseline { nudged: true, ..b };
        assert_eq!(TurnBaseline::parse(&nudged.to_line()), Some(nudged));

        assert!(is_stop_continuing(&json!({ "stop_hook_active": true })));
        assert!(is_stop_continuing(&json!({ "continuationActive": true })));
        assert!(!is_stop_continuing(&json!({ "stop_hook_active": false })));

        let claude: Value =
            serde_json::from_str(&stop_nudge_json(HookAgent::Claude, "log work")).unwrap();
        assert_eq!(claude["decision"], "block");
        assert_eq!(claude["reason"], "log work");

        let codex: Value =
            serde_json::from_str(&stop_nudge_json(HookAgent::Codex, "log work")).unwrap();
        assert_eq!(codex["decision"], "block");

        let agy: Value =
            serde_json::from_str(&stop_nudge_json(HookAgent::Antigravity, "log work")).unwrap();
        assert_eq!(agy["decision"], "continue");
        assert_eq!(agy["reason"], "log work");
    }

    #[test]
    fn stop_nudge_fires_once_on_unlogged_git_edits_and_skips_when_logged() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        fs::create_dir_all(&repo).unwrap();
        let git_ok = |args: &[&str]| {
            Command::new("git")
                .current_dir(&repo)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args([
                    "-c",
                    "init.defaultBranch=main",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false)
        };
        if !git_ok(&["init", "-q"]) {
            return;
        }
        fs::write(repo.join("file.txt"), "v1\n").unwrap();
        assert!(git_ok(&["add", "file.txt"]));
        assert!(git_ok(&["commit", "-q", "-m", "init"]));

        let session_path = dir.path().join("sess.json");
        record_turn_baseline(&session_path, &repo, || Some(10));

        // 1. No file edits -> no nudge
        assert!(
            maybe_stop_nudge(HookAgent::Claude, &session_path, &repo, false, || Some(10)).is_none()
        );

        // 2. Edit repo file without advancing latest_seq -> nudges once!
        fs::write(repo.join("file.txt"), "v2 edited\n").unwrap();
        let first = maybe_stop_nudge(HookAgent::Claude, &session_path, &repo, false, || Some(10));
        assert!(first.is_some());
        let parsed: Value = serde_json::from_str(&first.unwrap()).unwrap();
        assert_eq!(parsed["decision"], "block");

        // 3. Second Stop in the same turn -> self-limiting, does NOT nudge again
        assert!(
            maybe_stop_nudge(HookAgent::Claude, &session_path, &repo, false, || Some(10)).is_none()
        );

        // 4. Fresh turn + edit + latest_seq advanced -> no nudge
        record_turn_baseline(&session_path, &repo, || Some(10));
        fs::write(repo.join("file.txt"), "v3 edited again\n").unwrap();
        assert!(
            maybe_stop_nudge(
                HookAgent::Antigravity,
                &session_path,
                &repo,
                false,
                || Some(11)
            )
            .is_none()
        );

        // 5. Fresh turn + edit + continuing=true -> no nudge
        record_turn_baseline(&session_path, &repo, || Some(11));
        fs::write(repo.join("file.txt"), "v4 edited\n").unwrap();
        assert!(
            maybe_stop_nudge(HookAgent::Antigravity, &session_path, &repo, true, || Some(
                11
            ))
            .is_none()
        );

        // 6. Same turn with continuing=false -> Antigravity emits decision=continue
        let agy = maybe_stop_nudge(HookAgent::Antigravity, &session_path, &repo, false, || {
            Some(11)
        });
        let parsed_agy: Value = serde_json::from_str(&agy.unwrap()).unwrap();
        assert_eq!(parsed_agy["decision"], "continue");
    }
}
