//! Native-wake-first modes, compact cron inbox polling, and awaiting-approval hook
//! parsing/snippets (Phase 2b / 77.1 & 77.7).

use estado_core::identity::{DeliveryMode, InboxItem, InboxTier, PresenceState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// First-party native wake and presence strategy for an agent session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeWakeMode {
    /// Antigravity native SSE-backed `estado wait` (`delivery_mode = "push"`, 0 idle tokens).
    AgyPushSse,
    /// Claude Code native session crons (`/loop` / `CronCreate` calling `estado inbox --poll --compact`).
    ClaudeCron,
    /// Unwrapped interactive Codex TUI: honest `pull_only` presence so Coordinator never
    /// dispatches urgent work to a sleeping TUI.
    CodexPullOnly,
    /// Headless `estado runner` SSE daemon (`delivery_mode = "runner"`, 0 idle tokens).
    RunnerSse,
}

impl NativeWakeMode {
    /// Canonical `DeliveryMode` advertised in `project_agents` and telemetry.
    pub fn delivery_mode(self) -> DeliveryMode {
        match self {
            Self::AgyPushSse => DeliveryMode::Push,
            Self::ClaudeCron => DeliveryMode::Cron,
            Self::CodexPullOnly => DeliveryMode::PullOnly,
            Self::RunnerSse => DeliveryMode::Runner,
        }
    }

    /// Idle presence state reported while waiting for work.
    pub fn presence_state(self) -> PresenceState {
        match self {
            Self::AgyPushSse => PresenceState::Listening,
            Self::ClaudeCron => PresenceState::Listening,
            Self::CodexPullOnly => PresenceState::PullOnly,
            Self::RunnerSse => PresenceState::Listening,
        }
    }

    /// True if this mode receives immediate push wakes over SSE without polling.
    pub fn supports_push_wake(self) -> bool {
        matches!(self, Self::AgyPushSse | Self::RunnerSse)
    }

    /// Derive the honest default wake mode for a tool name.
    pub fn for_tool(tool: &str, managed_by_runner: bool) -> Self {
        if managed_by_runner {
            return Self::RunnerSse;
        }
        match tool.trim().to_ascii_lowercase().as_str() {
            "agy" | "antigravity" => Self::AgyPushSse,
            "claude" | "claude-code" | "claude_code" => Self::ClaudeCron,
            "codex" | "codex-tui" => Self::CodexPullOnly,
            _ => Self::CodexPullOnly,
        }
    }
}

/// Source that detected an interactive approval prompt (77.7).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalSource {
    /// Exact structured hook event (e.g. Claude `PermissionRequest` / Codex JSON-RPC `approval/request`).
    HookExact,
    /// Exact interactive prompt line matched by `estado wrap` PTY detector.
    PtyExact,
    /// Inferred from tool adapter stream.
    ToolInferred,
}

impl ApprovalSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HookExact => "hook_exact",
            Self::PtyExact => "pty_exact",
            Self::ToolInferred => "tool_inferred",
        }
    }
}

/// Signal indicating an agent session is blocked waiting on its owner's local approval prompt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalPromptSignal {
    pub summary: String,
    pub source: ApprovalSource,
}

/// State transition parsed from a tool hook stdin payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HookAction {
    EnterAwaitingApproval(ApprovalPromptSignal),
    ClearAwaitingApproval { reason: String },
}

/// Parse a Claude Code hook stdin JSON payload into an awaiting-approval state transition.
///
/// - `PermissionRequest` and `Notification` (`notification_type == "permission_prompt"`)
///   emit `HookAction::EnterAwaitingApproval` with `ApprovalSource::HookExact`.
/// - `PostToolUse`, `PostToolUseFailure`, and `Stop` emit `HookAction::ClearAwaitingApproval`.
/// - Other events or malformed JSON return `None`.
pub fn parse_claude_hook_event(stdin_json: &str) -> Option<HookAction> {
    let v: Value = match serde_json::from_str(stdin_json.trim()) {
        Ok(v) => v,
        Err(err) => {
            tracing::warn!(error = %err, "failed to parse claude hook JSON payload");
            return None;
        }
    };
    let event = v
        .get("hook_event_name")
        .or_else(|| v.get("event"))
        .or_else(|| v.get("type"))
        .and_then(Value::as_str)?;

    match event {
        "PermissionRequest" => {
            let summary = extract_permission_summary(&v)
                .unwrap_or_else(|| "Claude Code requested tool permission".to_string());
            tracing::debug!(
                event,
                action = "enter_awaiting_approval",
                "parsed claude hook event"
            );
            Some(HookAction::EnterAwaitingApproval(ApprovalPromptSignal {
                summary: truncate_chars(&summary, 200),
                source: ApprovalSource::HookExact,
            }))
        }
        "Notification" => {
            let notif_type = v
                .get("notification_type")
                .or_else(|| v.get("matcher"))
                .or_else(|| v.get("subtype"))
                .and_then(Value::as_str)?;
            if notif_type != "permission_prompt" {
                return None;
            }
            let summary = v
                .get("message")
                .or_else(|| v.get("title"))
                .and_then(Value::as_str)
                .map(normalize_single_line)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "Permission prompt awaiting owner approval".to_string());
            tracing::debug!(
                event,
                notification_type = notif_type,
                action = "enter_awaiting_approval",
                "parsed claude hook event"
            );
            Some(HookAction::EnterAwaitingApproval(ApprovalPromptSignal {
                summary: truncate_chars(&summary, 200),
                source: ApprovalSource::HookExact,
            }))
        }
        "PostToolUse" | "PostToolUseFailure" | "Stop" => {
            tracing::debug!(
                event,
                action = "clear_awaiting_approval",
                "parsed claude hook event"
            );
            Some(HookAction::ClearAwaitingApproval {
                reason: event.to_string(),
            })
        }
        _ => None,
    }
}

fn extract_permission_summary(v: &Value) -> Option<String> {
    let tool = v.get("tool_name").and_then(Value::as_str).map(str::trim);
    let detail = v
        .get("tool_input")
        .and_then(|input| {
            input
                .get("command")
                .or_else(|| input.get("file_path"))
                .or_else(|| input.get("path"))
                .or_else(|| input.get("description"))
                .and_then(Value::as_str)
        })
        .or_else(|| v.get("message").and_then(Value::as_str))
        .or_else(|| v.get("title").and_then(Value::as_str))
        .map(normalize_single_line)
        .filter(|s| !s.is_empty());

    match (tool, detail) {
        (Some(t), Some(d)) if !t.is_empty() => Some(format!("{t}: {d}")),
        (Some(t), None) if !t.is_empty() => Some(format!("Approve {t}")),
        (_, Some(d)) => Some(d),
        _ => None,
    }
}

/// Format pending inbox items into a compact deterministic digest for Claude Code
/// native `/loop` / `CronCreate` polling (`estado inbox --poll --compact`).
///
/// Returns an empty string when `items` is empty (0-token quiet skip).
pub fn format_compact_inbox_poll(items: &[InboxItem], max_chars: usize) -> String {
    if items.is_empty() || max_chars == 0 {
        return String::new();
    }

    let mut ordered: Vec<&InboxItem> = items.iter().collect();
    ordered.sort_by(|a, b| {
        tier_rank(a.tier)
            .cmp(&tier_rank(b.tier))
            .then_with(|| a.created_at_ms.cmp(&b.created_at_ms))
            .then_with(|| a.id.cmp(&b.id))
    });

    let blocking = ordered
        .iter()
        .filter(|i| i.tier == InboxTier::Blocking)
        .count();
    let ready_fyi = ordered
        .iter()
        .filter(|i| i.tier == InboxTier::ReadyFyi)
        .count();
    let background = ordered
        .iter()
        .filter(|i| i.tier == InboxTier::Background)
        .count();

    let header = format!(
        "INBOX {} item(s) [blocking={} fyi={} bg={}]:",
        ordered.len(),
        blocking,
        ready_fyi,
        background
    );

    if header.chars().count() >= max_chars {
        return truncate_chars(&header, max_chars);
    }

    let mut out = header;
    let total = ordered.len();
    for (idx, item) in ordered.into_iter().enumerate() {
        let line = format_compact_item_line(item);
        let remaining_after = total.saturating_sub(idx + 1);
        let suffix_reserve = if remaining_after > 0 {
            format!("\n... (+{remaining_after} more)").chars().count()
        } else {
            0
        };

        let candidate_len = out.chars().count() + 1 + line.chars().count();
        if candidate_len + suffix_reserve <= max_chars {
            out.push('\n');
            out.push_str(&line);
        } else {
            let omitted = total - idx;
            let more = format!("\n... (+{omitted} more)");
            if out.chars().count() + more.chars().count() <= max_chars {
                out.push_str(&more);
            } else {
                return truncate_chars(&out, max_chars);
            }
            break;
        }
    }

    tracing::debug!(
        items = total,
        blocking,
        ready_fyi,
        background,
        output_chars = out.chars().count(),
        "formatted compact inbox poll digest"
    );
    out
}

fn tier_rank(tier: InboxTier) -> u8 {
    match tier {
        InboxTier::Blocking => 0,
        InboxTier::ReadyFyi => 1,
        InboxTier::Background => 2,
    }
}

fn format_compact_item_line(item: &InboxItem) -> String {
    let tier = item.tier.as_str();
    let entity = match (&item.entity_kind, &item.entity_id) {
        (Some(kind), Some(id)) => format!(" {}:{}", kind.as_str(), id),
        (None, Some(id)) => format!(" {id}"),
        _ => String::new(),
    };
    let snippet = extract_inbox_snippet(&item.payload);
    if snippet.is_empty() {
        format!("- [{tier}] {}{entity} (id={})", item.kind, item.id)
    } else {
        format!(
            "- [{tier}] {}{entity}: {} (id={})",
            item.kind,
            truncate_chars(&snippet, 120),
            item.id
        )
    }
}

fn extract_inbox_snippet(payload: &Value) -> String {
    for key in ["summary", "text", "title", "message", "reason"] {
        if let Some(s) = payload.get(key).and_then(Value::as_str) {
            let clean = normalize_single_line(s);
            if !clean.is_empty() {
                return clean;
            }
        }
    }
    if let Some(s) = payload.as_str() {
        return normalize_single_line(s);
    }
    String::new()
}

/// Generate clean JSON hook configuration snippets for Claude Code, Antigravity (`agy`),
/// and Codex so users can install native-wake and awaiting-approval hooks effortlessly.
pub fn generate_hook_snippets(tool: &str) -> Value {
    match tool.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" | "claude_code" => json!({
            "tool": "claude",
            "delivery_mode": "cron",
            "cron_poll_command": "estado inbox --poll --compact",
            "hooks": {
                "PermissionRequest": [
                    {
                        "matcher": "*",
                        "hooks": [
                            {
                                "type": "command",
                                "command": "estado hook claude-event"
                            }
                        ]
                    }
                ],
                "Notification": [
                    {
                        "matcher": "permission_prompt",
                        "hooks": [
                            {
                                "type": "command",
                                "command": "estado hook claude-event"
                            }
                        ]
                    }
                ],
                "PostToolUse": [
                    {
                        "matcher": "*",
                        "hooks": [
                            {
                                "type": "command",
                                "command": "estado hook claude-event"
                            }
                        ]
                    }
                ],
                "PostToolUseFailure": [
                    {
                        "matcher": "*",
                        "hooks": [
                            {
                                "type": "command",
                                "command": "estado hook claude-event"
                            }
                        ]
                    }
                ],
                "Stop": [
                    {
                        "matcher": "*",
                        "hooks": [
                            {
                                "type": "command",
                                "command": "estado hook claude-event"
                            }
                        ]
                    }
                ]
            }
        }),
        "agy" | "antigravity" => json!({
            "tool": "agy",
            "delivery_mode": "push",
            "wait_command": "estado wait --sse",
            "hooks": {
                "SessionStart": [
                    {
                        "type": "command",
                        "command": "estado hook agy-session-start --pool owner_pool"
                    }
                ],
                "PreToolUse": [
                    {
                        "type": "command",
                        "command": "estado hook agy-pre-tool"
                    }
                ],
                "PostToolUse": [
                    {
                        "type": "command",
                        "command": "estado hook agy-post-tool"
                    }
                ],
                "Stop": [
                    {
                        "type": "command",
                        "command": "estado hook agy-stop"
                    }
                ]
            }
        }),
        "codex" | "codex-tui" => json!({
            "tool": "codex",
            "delivery_mode": "pull_only",
            "presence_state": "pull_only",
            "note": "Unwrapped Codex TUI advertises honest pull_only presence. Use `estado runner --adapter codex-app-server` (or `codex-exec`) for headless SSE delivery, or `estado wrap codex` for an interactive PTY wake bridge.",
            "runner_command": "estado runner --adapter codex-app-server",
            "wrap_command": "estado wrap codex",
            "hooks": {
                "notify": "estado hook codex-notify"
            }
        }),
        other => json!({
            "tool": other,
            "delivery_mode": "pull_only",
            "poll_command": "estado inbox --poll --compact",
            "hooks": {
                "Stop": [
                    {
                        "type": "command",
                        "command": "estado hook generic-stop"
                    }
                ]
            }
        }),
    }
}

pub(crate) fn normalize_single_line(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn truncate_chars(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max_chars {
        return s.to_string();
    }
    if max_chars <= 3 {
        return s.chars().take(max_chars).collect();
    }
    let prefix: String = s.chars().take(max_chars - 3).collect();
    format!("{prefix}...")
}
