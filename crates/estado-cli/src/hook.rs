//! `estado hook <claude|codex|antigravity> <session-start|prompt|post-tool-use|stop>`:
//! fast, silent, never-failing HTTP hook glue for AI coding agents.
//!
//! On `session-start` (main agent only — subagents are ignored), resolves the project over
//! HTTP using the paired `est_e_` spawner, transparently joins or reuses the conversation's
//! isolated `est_a_` session, and injects compact project context + presence instructions.

use crate::session::{
    EnrollParams, GlobalOpts, enroll_agent_session, find_agent_session, resolve_project,
};
use estado_core::domain::{Project, Question, QuestionState, Task, TaskStatus};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::str::FromStr;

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
    Prompt,
    PostToolUse,
    Stop,
}

impl FromStr for HookEvent {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "session-start" => Ok(HookEvent::SessionStart),
            "prompt" => Ok(HookEvent::Prompt),
            "post-tool-use" => Ok(HookEvent::PostToolUse),
            "stop" => Ok(HookEvent::Stop),
            other => Err(format!("unknown hook event {other:?}")),
        }
    }
}

#[derive(Clone, Debug)]
struct HookInput {
    session_id: Option<String>,
    cwd: PathBuf,
    is_subagent: bool,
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
    for key in ["workspaceRoots", "workspace_roots", "workspaces"] {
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

#[derive(Deserialize)]
struct OverviewSummaryWire {
    #[allow(dead_code)]
    project: Project,
    tasks: Vec<Task>,
}

/// Run a hook invocation. Always returns silently (never exits non-zero) so hooks never
/// disrupt an interactive agent session if the server is offline or the folder isn't tracked.
pub fn run_hook(agent_raw: &str, event_raw: &str) {
    let Ok(agent) = HookAgent::from_str(agent_raw) else {
        return;
    };
    let Ok(event) = HookEvent::from_str(event_raw) else {
        return;
    };
    if event != HookEvent::SessionStart {
        return;
    }

    let mut stdin_buf = String::new();
    let _ = std::io::stdin().read_to_string(&mut stdin_buf);
    let fallback_cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let input = parse_input(&stdin_buf, &fallback_cwd);
    if input.is_subagent {
        return;
    }

    let opts = GlobalOpts {
        dir: Some(input.cwd.clone()),
        server: None,
        project: None,
        actor: None,
        session: input.session_id.clone(),
        as_human: false,
        auto_join: true,
    };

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
    // ONLY when ESTADO_AUTO_JOIN=1 is explicitly set. That prevents ghost agents when
    // opening an agent for a quick question, and lets users explicitly say
    // "join estado project <slug> as <role>" from any folder.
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
            Err(_) => (0, 0, Vec::new()),
        },
        Err(_) => (0, 0, Vec::new()),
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
        Err(_) => 0,
    };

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
}
