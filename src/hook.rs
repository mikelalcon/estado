//! `estado hook AGENT EVENT`: silent, fast, never failing glue for agent hooks.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use crate::event::Event;
use crate::status::{self, StatusOpts};
use crate::store::Store;
use crate::{git, project, registry};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
    Antigravity,
}

impl Agent {
    pub fn name(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Antigravity => "antigravity",
        }
    }
}

impl FromStr for Agent {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, ()> {
        match s {
            "claude" => Ok(Agent::Claude),
            "codex" => Ok(Agent::Codex),
            "antigravity" => Ok(Agent::Antigravity),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookEvent {
    SessionStart,
    Prompt,
    Stop,
}

impl FromStr for HookEvent {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, ()> {
        match s {
            "session-start" => Ok(HookEvent::SessionStart),
            "prompt" => Ok(HookEvent::Prompt),
            "stop" => Ok(HookEvent::Stop),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct HookInput {
    pub session_id: Option<String>,
    pub cwd: PathBuf,
    pub continuing: bool,
    /// SessionStart `source`: "startup", "resume", "clear" or "compact".
    /// Absent (Codex, Antigravity) means "startup".
    pub source: Option<String>,
    /// Antigravity PreInvocation `initialNumSteps`: constant across model
    /// calls within a turn and advances on the next user turn.
    pub initial_num_steps: Option<u64>,
    /// Antigravity Stop `terminationReason` (e.g. "NO_TOOL_CALL", "USER_CANCELED").
    pub termination_reason: Option<String>,
    /// True when the hook was invoked from an Antigravity subagent.
    pub is_subagent: bool,
}

fn first_str(v: &serde_json::Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(|x| x.as_str()))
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

fn is_antigravity_subagent(v: &serde_json::Value, cwd: &Path) -> bool {
    v.get("isSubagent").and_then(|x| x.as_bool()) == Some(true)
        || first_str(v, &["parentConversationId", "parent_conversation_id"]).is_some()
        || is_subagent_worktree(cwd)
}

pub fn parse_input(json: &str, fallback_cwd: &Path) -> HookInput {
    let v: serde_json::Value = serde_json::from_str(json).unwrap_or(serde_json::Value::Null);
    let continuing = ["stop_hook_active", "continuationActive"]
        .iter()
        .any(|k| v.get(*k).and_then(|x| x.as_bool()) == Some(true));
    let cwd = first_str(&v, &["cwd", "workspace", "workingDirectory"])
        .map(PathBuf::from)
        .unwrap_or_else(|| fallback_cwd.to_path_buf());
    let is_subagent = is_antigravity_subagent(&v, &cwd);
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
        continuing,
        source: first_str(&v, &["source"]),
        initial_num_steps: v.get("initialNumSteps").and_then(|x| x.as_u64()),
        termination_reason: first_str(&v, &["terminationReason"]),
        is_subagent,
    }
}

pub fn session_start_json(agent: Agent, context: &str) -> String {
    let v = match agent {
        Agent::Claude | Agent::Codex => serde_json::json!({
            "hookSpecificOutput": {"hookEventName": "SessionStart", "additionalContext": context}
        }),
        Agent::Antigravity => serde_json::json!({
            "injectSteps": [{"systemMessage": {"systemMessage": context}}]
        }),
    };
    v.to_string()
}

/// Context for a prompt hook: Claude and Codex take `additionalContext`,
/// Antigravity's PreInvocation takes `injectSteps` (docs/research.md).
pub fn prompt_json(agent: Agent, context: &str) -> String {
    let v = match agent {
        Agent::Claude | Agent::Codex => serde_json::json!({
            "hookSpecificOutput": {"hookEventName": "UserPromptSubmit", "additionalContext": context}
        }),
        Agent::Antigravity => serde_json::json!({
            "injectSteps": [{"systemMessage": {"systemMessage": context}}]
        }),
    };
    v.to_string()
}

/// Added to the session-start summary when detail mode is on.
const DETAIL_HINT: &str = "Detail mode is on: give every task a brief with estado describe ID \"...\", and after each meaningful step record what changed, why, what's left and what to watch out for with estado context ID \"...\".";

/// Added to the session-start summary while the project has no description.
const ABOUT_HINT: &str = "This project has no description yet. Once you know what it is, run estado about \"...\" with one line (max 100 characters) saying what is being built, and run it again when your understanding changes.";

/// What the Claude session-start summary tells the agent about `estado wait`.
fn wait_hint(root: &Path, source: Option<&str>) -> String {
    let mut h = format!(
        "Keep `estado -C {} wait` running in the background (Bash run_in_background). When it ends, do what it printed, then start it again. If it fails, tell the user once and don't restart it. If it says it's already running, leave it. Main session only; never in subagents.",
        crate::proc::shell_quote(&root.display().to_string())
    );
    if source == Some("compact") {
        h.push_str(
            " The conversation was compacted: the waiter you started earlier is probably still running; start one only if you know it has ended.",
        );
    }
    h
}

/// What the Antigravity session-start summary tells the agent about `estado wait`.
fn antigravity_wait_hint(root: &Path) -> String {
    format!(
        "Keep `estado -C {} wait` running in the background (`run_command` with `WaitMsBeforeAsync: 500`, without `IsDaemon` or `NotificationTimeoutSeconds`). When it ends, do what it printed, then start it again. If it fails, tell the user once and don't restart it. If it says it's already running, leave it. Main session only; never in subagents.",
        crate::proc::shell_quote(&root.display().to_string())
    )
}

/// Write this session's SESSION line (when new) and the delivery lines for
/// pending recalls in ONE locked append; nothing to write means no lock at all.
/// Returns the instruction lines. Errors are logged, never fatal.
fn record_and_deliver(
    store: &Store,
    agent: Agent,
    input: &HookInput,
    now: &jiff::ZonedDateTime,
) -> Vec<String> {
    // An id with spaces or quotes would render an unparseable SESSION line.
    let valid_id = input
        .session_id
        .as_ref()
        .filter(|id| crate::commands::word("session id", id).is_ok());
    let new_session = |board: &crate::replay::Board| {
        valid_id
            .filter(|id| !board.current().sessions.iter().any(|s| &s.id == *id))
            .map(|id| Event::Session {
                agent: agent.name().to_string(),
                id: id.clone(),
                folder: Some(input.cwd.display().to_string()),
            })
    };
    let board = match store.board() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("estado hook: cannot read the log: {e}");
            return Vec::new();
        }
    };
    if new_session(&board).is_none()
        && board.current().pending_recalls().is_empty()
        && board.pending_messages().is_empty()
    {
        return Vec::new();
    }
    let stamp = crate::clock::stamp(now);
    store
        .transact_many(|board| {
            let mut lines = Vec::new();
            if let Some(ev) = new_session(board) {
                lines.push(crate::format::render_entry(&stamp, ev.name(), &ev.args()));
            }
            let (delivery, out) = crate::recall::plan_delivery(board, &stamp);
            lines.extend(delivery);
            Ok((lines, out))
        })
        .unwrap_or_else(|e| {
            eprintln!("estado hook: cannot update the log: {e}");
            Vec::new()
        })
}

/// After `/clear` the old conversation's waiter is dead weight: stop the one
/// registered for this agent process so the new conversation starts its own.
/// The hook's parent is the agent, or a shell wrapper whose parent is the agent.
fn stop_old_waiter(store: &Store) {
    let parent = crate::proc::parent();
    crate::recall::stop_waiter(store, parent);
    if let Some(g) = crate::proc::parent_of(parent).filter(|g| *g > 1) {
        crate::recall::stop_waiter(store, g);
    }
}

pub fn stop_json(agent: Agent, reason: &str) -> String {
    let decision = match agent {
        Agent::Claude | Agent::Codex => "block",
        Agent::Antigravity => "continue",
    };
    serde_json::json!({"decision": decision, "reason": reason}).to_string()
}

const STOP_REASON: &str = "estado: you changed files this turn but logged nothing — log progress (estado progress/done/ask …), then finish.";
const NUDGED: &str = "nudged";
const ACTIVE_WINDOW_SECS: i64 = 600;

fn turn_file(root: &Path, session_id: Option<&str>) -> PathBuf {
    let name = match session_id {
        Some(id) if !id.is_empty() => id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect(),
        _ => "default".to_string(),
    };
    root.join(project::DIR).join("turn").join(name)
}

/// Size of the log without the recall bookkeeping lines: those are written by
/// the viewer and the waiter mid-turn and are not the agent's progress.
/// The log's size without the lines the viewer and the waiter write (recalls, replies from
/// the viewer, messages), so only the agent's own logging counts as progress.
fn log_len(store: &Store) -> u64 {
    let Ok(bytes) = std::fs::read(store.log_path()) else {
        return 0;
    };
    String::from_utf8_lossy(&bytes)
        .lines()
        .filter(|l| {
            !matches!(
                l.split_whitespace().nth(1),
                Some("QUESTION_RECALLED" | "QUESTION_DELIVERED" | "MESSAGE" | "MESSAGE_DELIVERED")
            )
        })
        .map(|l| l.len() as u64 + 1)
        .sum()
}

pub fn run(
    agent: Agent,
    event: HookEvent,
    input: &HookInput,
    home: Option<&Path>,
    now: &jiff::ZonedDateTime,
) -> Option<String> {
    let root = project::find_root(&input.cwd, home)?;
    // Antigravity invokes SessionStart/PreInvocation/Stop inside subagents too.
    // Ignore them so subagents don't clobber RESUME, warn about the parent
    // session, or steal pending recalls/messages meant for the main session.
    if agent == Agent::Antigravity && input.is_subagent {
        return match event {
            HookEvent::SessionStart | HookEvent::Prompt => Some("{}".to_string()),
            HookEvent::Stop => None,
        };
    }
    // Any hook means an agent is at work here (see presence); errors are ignored.
    crate::presence::touch(&root);
    let store = Store::new(root.clone());
    if event == HookEvent::Stop {
        return stop(agent, input, &root, &store);
    }

    // Warning first: it must look at the log before this session is appended.
    let mut warning = None;
    if event == HookEvent::SessionStart
        && let Ok(board) = store.board()
        && let Some(last) = board.current().sessions.last()
        && !matches!(input.source.as_deref(), Some("clear" | "compact"))
        && Some(&last.id) != input.session_id.as_ref()
        && let Some(at) = board.last_at
        && now.timestamp().as_second() - at.as_second() <= ACTIVE_WINDOW_SECS
    {
        let short: String = last.id.chars().take(8).collect();
        warning = Some(format!(
            "WARNING another session ({} {short}…) looks active here; estado supports one main session per project.",
            last.agent
        ));
    }

    if event == HookEvent::SessionStart
        && ((agent == Agent::Claude && input.source.as_deref() == Some("clear"))
            || agent == Agent::Antigravity)
    {
        stop_old_waiter(&store);
    }
    // Deliver before rendering and before the turn baseline: the summary then
    // shows the question as delivered, and our own write is not "progress".
    let delivered = record_and_deliver(&store, agent, input, now);
    if let Some(h) = home
        && let Err(e) = registry::add(h, &root)
    {
        eprintln!("estado hook: cannot register project: {e}");
    }

    match event {
        HookEvent::SessionStart => {
            let board = store.board().ok()?;
            let opts = StatusOpts {
                full: false,
                now: now.timestamp(),
                home: home.map(Path::to_path_buf),
                git_repo: git::is_repo(&root),
            };
            let mut ctx = status::render(&board, &board.display_name(&root), &opts);
            if let Some(w) = warning {
                ctx = format!("{w}\n{ctx}");
            }
            if board.about.is_none() {
                ctx.push_str(&format!("\n{ABOUT_HINT}"));
            }
            if board.detail {
                ctx.push_str(&format!("\n{DETAIL_HINT}"));
            }
            if agent == Agent::Claude {
                ctx.push_str(&format!("\n{}", wait_hint(&root, input.source.as_deref())));
            } else if agent == Agent::Antigravity {
                ctx.push_str(&format!("\n{}", antigravity_wait_hint(&root)));
            }
            for l in &delivered {
                ctx.push_str(&format!("\n{l}"));
            }
            Some(session_start_json(agent, &ctx))
        }
        HookEvent::Prompt => {
            let path = turn_file(&root, input.session_id.as_deref());
            if agent == Agent::Antigravity {
                // Antigravity's PreInvocation fires before every model call in a
                // turn, not once per user prompt. Keep the turn's initial baseline
                // across invocations until Stop clears it or initialNumSteps moves.
                let key = turn_key(input);
                let keep = std::fs::read_to_string(&path).ok().is_some_and(|t| {
                    let mut parts = t.split_whitespace();
                    matches!(
                        (parts.next(), parts.next(), parts.next()),
                        (Some(_), Some(_), Some(prev)) if prev == key
                    )
                });
                if !keep {
                    let fp = git::turn_fingerprint(&input.cwd).unwrap_or_else(|| "-".into());
                    if let Some(dir) = path.parent() {
                        let _ = std::fs::create_dir_all(dir);
                    }
                    let _ = std::fs::write(&path, format!("{} {fp} {key}", log_len(&store)));
                }
            } else {
                let fp = git::turn_fingerprint(&input.cwd).unwrap_or_else(|| "-".into());
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                // A fresh baseline: also clears the "already nudged" marker.
                let _ = std::fs::write(&path, format!("{} {fp}", log_len(&store)));
            }
            if delivered.is_empty() {
                return (agent == Agent::Antigravity).then(|| "{}".to_string());
            }
            Some(prompt_json(agent, &delivered.join("\n")))
        }
        HookEvent::Stop => None,
    }
}

fn turn_key(input: &HookInput) -> String {
    input
        .initial_num_steps
        .map_or_else(|| "-".to_string(), |n| n.to_string())
}

fn stop(agent: Agent, input: &HookInput, root: &Path, store: &Store) -> Option<String> {
    if agent == Agent::Antigravity {
        return stop_antigravity(input, root, store);
    }
    if input.continuing {
        return None;
    }
    let path = turn_file(root, input.session_id.as_deref());
    let text = std::fs::read_to_string(&path).ok()?;
    let mut parts = text.trim().splitn(3, ' ');
    let (len, fp) = (parts.next()?, parts.next()?);
    if parts.next() == Some(NUDGED) {
        return None; // this turn already nudged once
    }
    if log_len(store) > len.parse::<u64>().ok()? || fp == "-" {
        return None;
    }
    if git::turn_fingerprint(&input.cwd).is_none_or(|now| now == fp) {
        return None;
    }
    // Self-limiting whatever the agent's loop-guard field says: the next
    // prompt hook writes a fresh baseline and re-arms the nudge.
    let _ = std::fs::write(&path, format!("{len} {fp} {NUDGED}"));
    Some(stop_json(agent, STOP_REASON))
}

fn stop_antigravity(input: &HookInput, root: &Path, store: &Store) -> Option<String> {
    let path = turn_file(root, input.session_id.as_deref());
    // Stop ends the turn whenever we do not force a continuation; removing the
    // turn file ensures the next PreInvocation starts a fresh baseline.
    if input.continuing {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    if let Some(reason) = input.termination_reason.as_deref()
        && reason != "NO_TOOL_CALL"
    {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    let text = std::fs::read_to_string(&path).ok()?;
    let tokens: Vec<&str> = text.split_whitespace().collect();
    let [len, fp, rest @ ..] = tokens.as_slice() else {
        let _ = std::fs::remove_file(&path);
        return None;
    };
    if rest.contains(&NUDGED) {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    let key = rest.first().copied().unwrap_or("-");
    let Ok(base_len) = len.parse::<u64>() else {
        let _ = std::fs::remove_file(&path);
        return None;
    };
    if log_len(store) > base_len || *fp == "-" {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    if git::turn_fingerprint(&input.cwd).is_none_or(|now| now == *fp) {
        let _ = std::fs::remove_file(&path);
        return None;
    }
    // Keep the turn file marked nudged while forcing continuation.
    let _ = std::fs::write(&path, format!("{len} {fp} {key} {NUDGED}"));
    Some(stop_json(Agent::Antigravity, STOP_REASON))
}
