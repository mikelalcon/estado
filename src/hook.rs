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

    pub fn delivery_mode(self) -> crate::agents::DeliveryMode {
        match self {
            Agent::Claude | Agent::Antigravity => crate::agents::DeliveryMode::Push,
            Agent::Codex => crate::agents::DeliveryMode::Pull,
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
    PostToolUse,
    Stop,
}

impl FromStr for HookEvent {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, ()> {
        match s {
            "session-start" => Ok(HookEvent::SessionStart),
            "prompt" => Ok(HookEvent::Prompt),
            "post-tool-use" => Ok(HookEvent::PostToolUse),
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

fn is_subagent_payload(v: &serde_json::Value, cwd: &Path) -> bool {
    v.get("isSubagent").and_then(|x| x.as_bool()) == Some(true)
        || v.get("is_subagent").and_then(|x| x.as_bool()) == Some(true)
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

pub fn parse_input(json: &str, fallback_cwd: &Path) -> HookInput {
    let v: serde_json::Value = serde_json::from_str(json).unwrap_or(serde_json::Value::Null);
    let continuing = ["stop_hook_active", "continuationActive"]
        .iter()
        .any(|k| v.get(*k).and_then(|x| x.as_bool()) == Some(true));
    let cwd = first_str(&v, &["cwd", "workspace", "workingDirectory"])
        .map(PathBuf::from)
        .unwrap_or_else(|| fallback_cwd.to_path_buf());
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

/// Context for a PostToolUse hook (Codex inbox poll while active).
pub fn post_tool_use_json(agent: Agent, context: &str) -> String {
    let v = match agent {
        Agent::Claude | Agent::Codex => serde_json::json!({
            "hookSpecificOutput": {"hookEventName": "PostToolUse", "additionalContext": context}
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
fn wait_hint(root: &Path, source: Option<&str>, handle: Option<&str>) -> String {
    let flag = handle.map_or(String::new(), |h| format!(" --agent {h}"));
    let mut h = format!(
        "Keep `estado -C {} wait{flag}` running in the background (Bash run_in_background). When it ends, do what it printed, then start it again. If it fails, tell the user once and don't restart it. If it says it's already running, leave it. Main session only; never in subagents.",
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
fn antigravity_wait_hint(root: &Path, handle: Option<&str>) -> String {
    let flag = handle.map_or(String::new(), |h| format!(" --agent {h}"));
    format!(
        "Keep `estado -C {} wait{flag}` running in the background (`run_command` with `WaitMsBeforeAsync: 500`, without `IsDaemon` or `NotificationTimeoutSeconds`). When it ends, do what it printed, then start it again. If it fails, tell the user once and don't restart it. If it says it's already running, leave it. Main session only; never in subagents.",
        crate::proc::shell_quote(&root.display().to_string())
    )
}

fn has_pending_for(board: &crate::replay::Board, handle: Option<&str>) -> bool {
    let has_recalls =
        board.takes_master_items(handle) && !board.current().pending_recalls().is_empty();
    let has_msgs = match handle {
        None => !board.pending_messages_unscoped().is_empty(),
        Some(h) => !board.pending_messages_for(h).is_empty(),
    };
    has_recalls || has_msgs
}

/// Write this session's AGENT_JOIN / SESSION lines (when new), retire stale/cleared same-tool
/// sessions on `SessionStart`, and deliver pending recalls/messages routed to this agent in ONE
/// locked append; nothing to write means no lock at all.
/// Returns `(agent_handle, instruction_lines)`. Errors are logged, never fatal.
fn record_and_deliver(
    store: &Store,
    agent: Agent,
    event: HookEvent,
    input: &HookInput,
    now: &jiff::ZonedDateTime,
) -> (Option<String>, Vec<String>) {
    // An id with spaces or quotes would render an unparseable SESSION/AGENT_JOIN line.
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
            return (None, Vec::new());
        }
    };
    // Guard against undetected subagents firing `PreInvocation`/`Prompt` in the same workspace
    // while another live main session already runs `estado wait`: never auto-join or steal messages.
    if event == HookEvent::Prompt
        && let Some(id) = valid_id
        && board.agent_by_session(id).is_none()
        && !board.agents.is_empty()
        && crate::recall::live_waiters(store) > 0
    {
        return (None, Vec::new());
    }
    let (existing_handle, needs_join) = match valid_id {
        Some(id) => match board.agent_by_session(id) {
            Some(info) if info.active => (Some(info.handle.clone()), false),
            Some(info) => (Some(info.handle.clone()), true),
            None => (None, true),
        },
        None => (None, false),
    };
    let is_clear = event == HookEvent::SessionStart && input.source.as_deref() == Some("clear");
    if !needs_join
        && !is_clear
        && new_session(&board).is_none()
        && !has_pending_for(&board, existing_handle.as_deref())
    {
        if let (Some(id), Some(h)) = (valid_id, existing_handle.as_deref()) {
            write_agent_cache(&store.root, id, h);
        }
        return (existing_handle, Vec::new());
    }
    let stamp = crate::clock::stamp(now);
    let mut retired_handles: Vec<String> = Vec::new();
    let (handle, delivered) = store
        .transact_many(|board| {
            let mut sim = board.clone();
            let mut lines = Vec::new();
            let push_ev = |sim: &mut crate::replay::Board, lines: &mut Vec<String>, ev: Event| {
                let line = crate::format::render_entry(&stamp, ev.name(), &ev.args());
                sim.push(&crate::format::parse_line(&line));
                lines.push(line);
            };

            // On `/clear`, retire the previous active same-tool session cleanly so the new
            // conversation does not become a second ghost agent behind a dead master.
            if is_clear && let Some(id) = valid_id {
                let old_handles: Vec<String> = sim
                    .agents
                    .values()
                    .filter(|a| a.active && a.tool == agent.name() && a.session_id != *id)
                    .map(|a| a.handle.clone())
                    .collect();
                for old_h in old_handles {
                    retired_handles.push(old_h.clone());
                    push_ev(
                        &mut sim,
                        &mut lines,
                        Event::AgentLeave {
                            handle: old_h,
                            reason: Some("cleared".into()),
                        },
                    );
                }
            } else if event == HookEvent::SessionStart
                && let Some(id) = valid_id
                && let Some(master_h) = sim.master.clone()
                && let Some(m) = sim.agents.get(&master_h)
                && m.active
                && m.tool == agent.name()
                && m.session_id != *id
                && !crate::recall::has_live_waiter_for(store, &master_h)
                && now.timestamp().as_second() - m.last_seen.as_second() > ACTIVE_WINDOW_SECS
            {
                // Liveness failover: stale same-tool master with no live waiter is retired
                // when a fresh session starts so restarted solo workflows never blackhole.
                push_ev(
                    &mut sim,
                    &mut lines,
                    Event::AgentLeave {
                        handle: master_h,
                        reason: Some("stale session".into()),
                    },
                );
            }

            let handle = if let Some(id) = valid_id {
                match sim.agent_by_session(id) {
                    Some(info) if info.active => Some(info.handle.clone()),
                    Some(info) => {
                        let h = info.handle.clone();
                        let color = info.color.clone();
                        push_ev(
                            &mut sim,
                            &mut lines,
                            Event::AgentJoin {
                                handle: h.clone(),
                                tool: agent.name().to_string(),
                                color,
                                mode: agent.delivery_mode(),
                                session_id: id.clone(),
                                folder: Some(input.cwd.display().to_string()),
                            },
                        );
                        Some(h)
                    }
                    None => {
                        let (h, color) = sim.allocate_agent(agent.name(), id);
                        push_ev(
                            &mut sim,
                            &mut lines,
                            Event::AgentJoin {
                                handle: h.clone(),
                                tool: agent.name().to_string(),
                                color,
                                mode: agent.delivery_mode(),
                                session_id: id.clone(),
                                folder: Some(input.cwd.display().to_string()),
                            },
                        );
                        Some(h)
                    }
                }
            } else {
                None
            };
            if let Some(ev) = new_session(&sim) {
                push_ev(&mut sim, &mut lines, ev);
            }
            let scope_to_handle = sim.agents.len() > 1
                || sim.pending_messages().iter().any(|m| m.to.is_some())
                || handle
                    .as_deref()
                    .is_some_and(|h| sim.master.as_deref().is_some_and(|m| m != h));
            let delivery_agent = if scope_to_handle {
                handle.as_deref()
            } else {
                None
            };
            let (delivery, out) = crate::recall::plan_delivery_for(&sim, &stamp, delivery_agent);
            lines.extend(delivery);
            Ok((lines, (handle, out)))
        })
        .unwrap_or_else(|e| {
            eprintln!("estado hook: cannot update the log: {e}");
            (existing_handle, Vec::new())
        });
    for old_h in retired_handles {
        crate::recall::stop_waiter_for_handle(store, &old_h);
    }
    if let (Some(id), Some(h)) = (valid_id, handle.as_deref()) {
        write_agent_cache(&store.root, id, h);
    }
    (handle, delivered)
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
const INBOX_DRAINED: &str = "inbox_drained";
const ACTIVE_WINDOW_SECS: i64 = 600;

static TURN_TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn atomic_write_turn(path: &Path, content: &str) {
    let Some(dir) = path.parent() else {
        return;
    };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let seq = TURN_TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".tmp-{}-{seq}", std::process::id()));
    if std::fs::write(&tmp, content).is_err() {
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    if std::fs::rename(&tmp, path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

fn sanitize_id(id: &str) -> String {
    id.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn turn_file(root: &Path, session_id: Option<&str>) -> PathBuf {
    let name = match session_id {
        Some(id) if !id.is_empty() => sanitize_id(id),
        _ => "default".to_string(),
    };
    root.join(project::DIR).join("turn").join(name)
}

fn agent_cache_file(root: &Path, session_id: &str) -> PathBuf {
    root.join(project::DIR)
        .join("turn")
        .join(format!("agent-{}", sanitize_id(session_id)))
}

fn read_agent_cache(root: &Path, session_id: &str) -> Option<String> {
    let text = std::fs::read_to_string(agent_cache_file(root, session_id)).ok()?;
    let handle = text.trim();
    crate::agents::is_valid_handle(handle).then(|| handle.to_string())
}

fn write_agent_cache(root: &Path, session_id: &str, handle: &str) {
    let path = agent_cache_file(root, session_id);
    if std::fs::read_to_string(&path)
        .ok()
        .is_some_and(|cur| cur.trim() == handle)
    {
        return;
    }
    atomic_write_turn(&path, handle);
}

/// Resolve the agent handle for `session_id` via the fast turn cache file first,
/// falling back to `.estado/log` only on a cache miss (and populating the cache).
fn resolve_hook_handle(root: &Path, store: &Store, session_id: Option<&str>) -> Option<String> {
    let sid = session_id.filter(|id| crate::commands::word("session id", id).is_ok())?;
    if let Some(h) = read_agent_cache(root, sid) {
        return Some(h);
    }
    let board = store.board().ok()?;
    let info = board.agent_by_session(sid)?;
    write_agent_cache(root, sid, &info.handle);
    Some(info.handle.clone())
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
    // Ignore subagent hooks across all agents so subagents never clobber RESUME,
    // kill the parent session's waiter, or steal pending recalls/messages.
    if input.is_subagent {
        return match event {
            HookEvent::SessionStart | HookEvent::Prompt if agent == Agent::Antigravity => {
                Some("{}".to_string())
            }
            _ => None,
        };
    }
    // Any hook means an agent is at work here (see presence); errors are ignored.
    crate::presence::touch(&root);
    let store = Store::new(root.clone());
    if event == HookEvent::PostToolUse {
        return post_tool_use(agent, input, &root, &store, now);
    }
    if event == HookEvent::Stop {
        return stop(agent, input, &root, &store, now);
    }

    // Fast path for Antigravity PreInvocation (fires before every LLM step in a turn):
    // when this session already has a cached agent handle, `.estado/inbox/` is in sync,
    // and its inbox has nothing pending, skip replaying `.estado/log` completely.
    if agent == Agent::Antigravity
        && event == HookEvent::Prompt
        && let Some(sid) = input
            .session_id
            .as_deref()
            .filter(|id| crate::commands::word("session id", id).is_ok())
        && let Some(cached_handle) = read_agent_cache(&root, sid)
        && !crate::inbox::needs_resync(&root, &store.log_path())
        && !crate::inbox::has_pending(&root, Some(&cached_handle))
    {
        update_antigravity_turn_baseline(&root, &store, input);
        return Some("{}".to_string());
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
            "NOTE another session ({} {short}…) is active here; coordinate via `estado agents`, claims, and `@agent` messages.",
            last.agent
        ));
    }

    // Only stop the previous conversation's waiter on an explicit `/clear` (never unconditionally
    // on every Antigravity SessionStart, which can SIGTERM a sibling or parent session's waiter).
    if event == HookEvent::SessionStart
        && agent == Agent::Claude
        && input.source.as_deref() == Some("clear")
    {
        stop_old_waiter(&store);
    }
    // Deliver before rendering and before the turn baseline: the summary then
    // shows the question as delivered, and our own write is not "progress".
    let (agent_handle, delivered) = record_and_deliver(&store, agent, event, input, now);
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
            if let Some(ref handle) = agent_handle {
                let role = if board.master.as_deref() == Some(handle.as_str()) {
                    "master"
                } else {
                    "worker"
                };
                ctx.push_str(&format!(
                    "\nYou are @{handle} ({role}). Pass --as {handle} or set ESTADO_AGENT={handle} in multi-agent projects."
                ));
            }
            if board.about.is_none() {
                ctx.push_str(&format!("\n{ABOUT_HINT}"));
            }
            if board.detail {
                ctx.push_str(&format!("\n{DETAIL_HINT}"));
            }
            if agent == Agent::Claude {
                ctx.push_str(&format!(
                    "\n{}",
                    wait_hint(&root, input.source.as_deref(), agent_handle.as_deref())
                ));
            } else if agent == Agent::Antigravity {
                ctx.push_str(&format!(
                    "\n{}",
                    antigravity_wait_hint(&root, agent_handle.as_deref())
                ));
            }
            for l in &delivered {
                ctx.push_str(&format!("\n{l}"));
            }
            Some(session_start_json(agent, &ctx))
        }
        HookEvent::Prompt => {
            if agent == Agent::Antigravity {
                update_antigravity_turn_baseline(&root, &store, input);
            } else {
                let path = turn_file(&root, input.session_id.as_deref());
                let fp = git::turn_fingerprint(&input.cwd).unwrap_or_else(|| "-".into());
                // A fresh baseline: also clears the "already nudged" and "inbox_drained" markers.
                atomic_write_turn(&path, &format!("{} {fp}", log_len(&store)));
            }
            if delivered.is_empty() {
                return (agent == Agent::Antigravity).then(|| "{}".to_string());
            }
            Some(prompt_json(agent, &delivered.join("\n")))
        }
        HookEvent::PostToolUse | HookEvent::Stop => None,
    }
}

fn update_antigravity_turn_baseline(root: &Path, store: &Store, input: &HookInput) {
    // Antigravity's PreInvocation fires before every model call in a
    // turn, not once per user prompt. Keep the turn's initial baseline
    // across invocations until Stop clears it or initialNumSteps moves.
    let path = turn_file(root, input.session_id.as_deref());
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
        atomic_write_turn(&path, &format!("{} {fp} {key}", log_len(store)));
    }
}

fn post_tool_use(
    agent: Agent,
    input: &HookInput,
    root: &Path,
    store: &Store,
    now: &jiff::ZonedDateTime,
) -> Option<String> {
    if crate::inbox::needs_resync(root, &store.log_path()) {
        let _ = store.resync_inboxes();
    }
    let handle = resolve_hook_handle(root, store, input.session_id.as_deref());
    if !crate::inbox::has_pending(root, handle.as_deref()) {
        return None;
    }
    let delivered = crate::recall::deliver_for(store, handle.as_deref(), now).unwrap_or_else(|e| {
        eprintln!("estado hook: cannot update the log: {e}");
        Vec::new()
    });
    if delivered.is_empty() {
        return None;
    }
    Some(post_tool_use_json(agent, &delivered.join("\n")))
}

fn turn_key(input: &HookInput) -> String {
    input
        .initial_num_steps
        .map_or_else(|| "-".to_string(), |n| n.to_string())
}

fn unlogged_edit_nudge(
    agent: Agent,
    input: &HookInput,
    root: &Path,
    store: &Store,
) -> Option<String> {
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
    atomic_write_turn(&path, &format!("{len} {fp} {NUDGED}"));
    Some(stop_json(agent, STOP_REASON))
}

fn stop(
    agent: Agent,
    input: &HookInput,
    root: &Path,
    store: &Store,
    now: &jiff::ZonedDateTime,
) -> Option<String> {
    if agent == Agent::Antigravity {
        return stop_antigravity(input, root, store);
    }
    if !input.continuing
        && let Some(nudge) = unlogged_edit_nudge(agent, input, root, store)
    {
        return Some(nudge);
    }
    if agent == Agent::Codex {
        // Guard against infinite Stop continuation loops while still allowing a single inbox
        // drain after an unlogged-edit continuation turn.
        let path = turn_file(root, input.session_id.as_deref());
        let turn_text = std::fs::read_to_string(&path).unwrap_or_default();
        let already_drained = turn_text.split_whitespace().any(|t| t == INBOX_DRAINED);
        if input.continuing && already_drained {
            return None;
        }
        if crate::inbox::needs_resync(root, &store.log_path()) {
            let _ = store.resync_inboxes();
        }
        let handle = resolve_hook_handle(root, store, input.session_id.as_deref());
        if crate::inbox::has_pending(root, handle.as_deref()) {
            let delivered = crate::recall::deliver_for(store, handle.as_deref(), now)
                .unwrap_or_else(|e| {
                    eprintln!("estado hook: cannot update the log: {e}");
                    Vec::new()
                });
            if !delivered.is_empty() {
                if !already_drained {
                    let next_text = if turn_text.trim().is_empty() {
                        format!("0 - {INBOX_DRAINED}")
                    } else {
                        format!("{} {INBOX_DRAINED}", turn_text.trim())
                    };
                    atomic_write_turn(&path, &next_text);
                }
                return Some(stop_json(
                    Agent::Codex,
                    &format!(
                        "estado inbox — handle these before going idle:\n{}",
                        delivered.join("\n")
                    ),
                ));
            }
        }
    }
    None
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
    atomic_write_turn(&path, &format!("{len} {fp} {key} {NUDGED}"));
    Some(stop_json(Agent::Antigravity, STOP_REASON))
}
