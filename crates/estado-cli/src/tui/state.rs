#![allow(dead_code)]

//! Shared state, wire models, view enums, overlay modals, and click hit-test regions
//! for the Mission Control Terminal TUI (`estado tui`, MS4: #136–#140).
//!
//! This file is the stable contract shared across:
//! - `tui/engine.rs` (multi-server HTTP + live SSE background engine)
//! - `tui/actions.rs` (interactive mutations + RAM-only human step-up)
//! - `tui/views.rs` (full 7-view Mission Control ratatui renderers)
//! - `tui/overlays.rs` (Ctrl+K Quick Jump, ? Help, Composer/Step-Up modals, mouse helpers)
//! - `tui/mod.rs` (event loop, keyboard/mouse dispatch, terminal lifecycle)

use super::actions::{ActionId, TuiAction};
use super::text_input::TextInput;
use estado_core::clock;
use estado_core::domain::{
    Artifact, ArtifactKind, ArtifactStatus, ContextCapsule, Decision, DecisionStatus, EntityKind,
    Epic, EventEnvelope, Message, Milestone, PickHistoryEntry, Project, Question, QuestionState,
    Room, SearchHit, SubscriptionState, Task, TaskStatus, Thread, ThreadSubscription,
};
use estado_core::identity::{AgentTelemetry, InboxItem, PresenceState, ProjectAgent};
use estado_core::metrics::{
    BurnupSeries, CriticalPath, EpicRollup, EtaBand, MilestoneRollup, NextDeliverable, TaskRollup,
};
use ratatui::layout::Rect;
use ratatui::widgets::ListState;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

// ---------------------------------------------------------------------------
// Wire Types (HTTP JSON)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct TuiServerInfo {
    pub name: String,
    pub server_url: String,
    pub owner_handle: String,
    pub is_default: bool,
    pub human_handle: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TuiProjectSummary {
    #[serde(flatten)]
    pub project: Project,
    #[serde(default)]
    pub done_tasks: usize,
    #[serde(default)]
    pub total_tasks: usize,
    #[serde(default)]
    pub open_questions: usize,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct TuiOverviewMetrics {
    #[serde(default)]
    pub milestone_rollups: Vec<MilestoneRollup>,
    #[serde(default)]
    pub epic_rollups: Vec<EpicRollup>,
    #[serde(default)]
    pub task_rollups: Vec<TaskRollup>,
    #[serde(default)]
    pub eta_summary: Option<EtaBand>,
    #[serde(default)]
    pub burnup: Option<BurnupSeries>,
    #[serde(default)]
    pub critical_path: Option<CriticalPath>,
    #[serde(default)]
    pub next_deliverable: Option<NextDeliverable>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TuiOverviewWire {
    pub project: Project,
    #[serde(default)]
    pub milestones: Vec<Milestone>,
    #[serde(default)]
    pub epics: Vec<Epic>,
    #[serde(default)]
    pub tasks: Vec<Task>,
    #[serde(default)]
    pub metrics: TuiOverviewMetrics,
    #[serde(default)]
    pub insights_count: usize,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AgentRosterWire {
    #[serde(flatten)]
    pub agent: ProjectAgent,
    #[serde(default)]
    pub telemetry: Option<AgentTelemetry>,
    #[serde(default)]
    pub active_lease_count: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct InboxCountsWire {
    #[serde(default)]
    pub blocking: usize,
    #[serde(default)]
    pub ready_fyi: usize,
    #[serde(default)]
    pub background: usize,
    #[serde(default)]
    pub total: usize,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct CalmInboxWire {
    #[serde(default)]
    pub blocking: Vec<InboxItem>,
    #[serde(default)]
    pub ready_fyi: Vec<InboxItem>,
    #[serde(default)]
    pub background: Vec<InboxItem>,
    #[serde(default)]
    pub counts: InboxCountsWire,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ProjectMemberWire {
    pub principal_id: String,
    #[serde(default)]
    pub handle: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TuiArtifactWire {
    #[serde(flatten)]
    pub artifact: Artifact,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub created_by_handle: Option<String>,
    #[serde(default)]
    pub updated_by_handle: Option<String>,
}

impl TuiArtifactWire {
    pub fn code(&self) -> String {
        if self.code.is_empty() {
            self.artifact.code()
        } else {
            self.code.clone()
        }
    }
}

/// Complete point-in-time snapshot of the active project fetched over HTTP.
#[derive(Clone, Debug)]
pub struct TuiSnapshot {
    pub project: Project,
    pub milestones: Vec<Milestone>,
    pub epics: Vec<Epic>,
    pub tasks: Vec<Task>,
    pub metrics: TuiOverviewMetrics,
    pub questions: Vec<Question>,
    pub decisions: Vec<Decision>,
    pub artifacts: Vec<TuiArtifactWire>,
    pub agents: Vec<AgentRosterWire>,
    pub events: Vec<EventEnvelope>,
    pub inbox: CalmInboxWire,
    pub rooms: Vec<Room>,
    pub threads: Vec<Thread>,
    pub member_handles: HashMap<String, String>,
    /// Principal of the TUI's own credential (`/v1/auth/me`): whose inbox and thread
    /// subscriptions these are (#162).
    pub me_principal_id: Option<String>,
    pub fetched_at_ms: i64,
}

impl TuiSnapshot {
    pub fn resolve_handle(&self, principal_id: &str) -> String {
        for entry in &self.agents {
            if entry.agent.principal_id.0 == principal_id {
                return format!("@{}", entry.agent.handle);
            }
        }
        if let Some(h) = self.member_handles.get(principal_id) {
            return format!("@{h}");
        }
        short_principal_id(principal_id)
    }

    pub fn is_agent_principal(&self, principal_id: &str) -> bool {
        self.agents
            .iter()
            .any(|a| a.agent.principal_id.0 == principal_id)
    }

    pub fn active_working_agent_for_task(&self, task: &Task) -> Option<&AgentRosterWire> {
        if task.status != TaskStatus::InProgress {
            return None;
        }
        let is_online = |a: &AgentRosterWire| {
            a.agent.active
                && matches!(
                    a.telemetry.as_ref().map(|t| t.presence_state),
                    Some(
                        PresenceState::Active
                            | PresenceState::Listening
                            | PresenceState::AwaitingApproval
                            | PresenceState::PullOnly
                    )
                )
        };
        if let Some(ref pid) = task.assignee_principal_id
            && let Some(found) = self
                .agents
                .iter()
                .find(|a| &a.agent.principal_id == pid && is_online(a))
        {
            return Some(found);
        }
        self.agents.iter().find(|a| {
            is_online(a)
                && a.telemetry
                    .as_ref()
                    .and_then(|t| t.current_task_id.as_ref())
                    == Some(&task.id)
        })
    }
}

pub fn short_principal_id(id: &str) -> String {
    let trimmed = id.strip_prefix("prn_").unwrap_or(id);
    if trimmed.len() <= 10 {
        trimmed.to_string()
    } else {
        format!("{}…", &trimmed[..8])
    }
}

// ---------------------------------------------------------------------------
// Navigation, Views, Overlays & Mouse Hit-Testing
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SseStatus {
    Connecting,
    Connected,
    Reconnecting(String),
    /// The server refused the credential for the live stream (e.g. `HTTP 401`); the engine
    /// has stopped retrying (#160).
    AuthRejected(String),
}

impl SseStatus {
    /// Header badge text and colour. Whenever the stream isn't live, it also says how old the
    /// data on screen is (`data_age_ms`, from the snapshot's fetch time), e.g.
    /// `◌ reconnecting · data 2m old` (#160).
    pub fn header_label(&self, data_age_ms: Option<i64>) -> (String, ratatui::style::Color) {
        use ratatui::style::Color;
        let age = data_age_ms
            .map(|ms| format!(" · data {} old", format_duration_ms(ms)))
            .unwrap_or_default();
        match self {
            Self::Connected => ("● LIVE".to_string(), Color::Green),
            Self::Connecting => (format!("◌ connecting{age}"), Color::Yellow),
            Self::Reconnecting(_) => (format!("◌ reconnecting{age}"), Color::LightRed),
            Self::AuthRejected(reason) => (
                format!("✖ auth rejected ({reason}) · relaunch or run `estado login`{age}"),
                Color::Red,
            ),
        }
    }
}

#[cfg(test)]
mod live_status_tests {
    use super::SseStatus;
    use crate::tui::views::test_support::{NOW, app, draw, screen};
    use ratatui::style::Color;

    #[test]
    fn header_label_adds_data_age_only_when_not_live() {
        let age = Some(125_000);
        assert_eq!(
            SseStatus::Connected.header_label(age),
            ("● LIVE".to_string(), Color::Green)
        );
        assert_eq!(
            SseStatus::Reconnecting("refused".into())
                .header_label(age)
                .0,
            "◌ reconnecting · data 2m old"
        );
        assert_eq!(
            SseStatus::Reconnecting("refused".into())
                .header_label(None)
                .0,
            "◌ reconnecting",
            "no snapshot yet: no age to show"
        );
        assert_eq!(
            SseStatus::Connecting.header_label(Some(4_000)).0,
            "◌ connecting · data 4s old"
        );
        let (label, color) = SseStatus::AuthRejected("HTTP 401".into()).header_label(age);
        assert_eq!(
            label,
            "✖ auth rejected (HTTP 401) · relaunch or run `estado login` · data 2m old"
        );
        assert_eq!(color, Color::Red);
    }

    /// #160: when the stream is down the header says how old the data on screen is.
    #[test]
    fn header_shows_data_age_when_not_live() {
        let mut app = app();
        if let Some(snap) = app.snapshot.as_mut() {
            snap.fetched_at_ms = NOW - 125_000;
        }
        app.sse_status = SseStatus::Connected;
        let live = screen(&draw(&mut app, 170, 46));
        assert!(live.contains("● LIVE"), "{live}");
        assert!(
            !live.contains("data 2m old"),
            "live data needs no age:\n{live}"
        );

        app.sse_status = SseStatus::Reconnecting("connection refused".into());
        let s = screen(&draw(&mut app, 170, 46));
        // #161: the ◌ is an animated spinner on screen.
        let spin = crate::tui::charts::spinner(NOW);
        assert!(
            s.contains(&format!("{spin} reconnecting · data 2m old")),
            "{s}"
        );
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActiveView {
    Overview,
    Board,
    Inbox,
    Rooms,
    Decisions,
    Timeline,
    Party,
    Artifacts,
}

impl ActiveView {
    pub const ALL: [Self; 8] = [
        Self::Overview,
        Self::Board,
        Self::Inbox,
        Self::Rooms,
        Self::Decisions,
        Self::Timeline,
        Self::Party,
        Self::Artifacts,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Board => "Board",
            Self::Inbox => "Needs You",
            Self::Rooms => "Rooms",
            Self::Decisions => "Decisions",
            Self::Timeline => "Timeline",
            Self::Party => "Party",
            Self::Artifacts => "Artifacts",
        }
    }

    pub fn key_num(self) -> char {
        match self {
            Self::Overview => '1',
            Self::Board => '2',
            Self::Inbox => '3',
            Self::Rooms => '4',
            Self::Decisions => '5',
            Self::Timeline => '6',
            Self::Party => '7',
            Self::Artifacts => '8',
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|&v| v == self).unwrap_or(0)
    }

    pub fn from_key_num(c: char) -> Option<Self> {
        Self::ALL.into_iter().find(|v| v.key_num() == c)
    }

    pub fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    pub fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    /// Views whose right-hand pane (task / question / decision / artifact inspector, thread messages) can
    /// take keyboard focus.
    pub fn has_inspector(self) -> bool {
        matches!(
            self,
            Self::Board | Self::Inbox | Self::Rooms | Self::Decisions | Self::Artifacts
        )
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ArtifactKindFilter {
    #[default]
    All,
    Plan,
    Report,
    Spec,
    Review,
    Verification,
    DiffSummary,
    Attachment,
}

impl ArtifactKindFilter {
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Plan,
            Self::Plan => Self::Report,
            Self::Report => Self::Spec,
            Self::Spec => Self::Review,
            Self::Review => Self::Verification,
            Self::Verification => Self::DiffSummary,
            Self::DiffSummary => Self::Attachment,
            Self::Attachment => Self::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "all kinds",
            Self::Plan => "plan",
            Self::Report => "report",
            Self::Spec => "spec",
            Self::Review => "review",
            Self::Verification => "verification",
            Self::DiffSummary => "diff_summary",
            Self::Attachment => "attachment",
        }
    }

    pub fn matches(self, kind: ArtifactKind) -> bool {
        match self {
            Self::All => true,
            Self::Plan => kind == ArtifactKind::Plan,
            Self::Report => kind == ArtifactKind::Report,
            Self::Spec => kind == ArtifactKind::Spec,
            Self::Review => kind == ArtifactKind::Review,
            Self::Verification => kind == ArtifactKind::Verification,
            Self::DiffSummary => kind == ArtifactKind::DiffSummary,
            Self::Attachment => kind == ArtifactKind::Attachment,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusZone {
    SidebarProjects,
    /// Rooms view only: the Rooms column left of Threads (#159).
    RoomsList,
    MainList,
    MainSecondary,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BoardInspectorTab {
    Details,
    Capsule,
    Chat,
}

impl BoardInspectorTab {
    pub fn next(self) -> Self {
        match self {
            Self::Details => Self::Capsule,
            Self::Capsule => Self::Chat,
            Self::Chat => Self::Details,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Details => Self::Chat,
            Self::Capsule => Self::Details,
            Self::Chat => Self::Capsule,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Details => "Details",
            Self::Capsule => "Capsule",
            Self::Chat => "Chat",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InboxTierTab {
    Blocking,
    /// `message.mention` items from every delivery tier: a mention is its own category (#147).
    Mentions,
    ReadyFyi,
    Background,
}

impl InboxTierTab {
    pub fn next(self) -> Self {
        match self {
            Self::Blocking => Self::Mentions,
            Self::Mentions => Self::ReadyFyi,
            Self::ReadyFyi => Self::Background,
            Self::Background => Self::Blocking,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Blocking => Self::Background,
            Self::Mentions => Self::Blocking,
            Self::ReadyFyi => Self::Mentions,
            Self::Background => Self::ReadyFyi,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Blocking => "Blocking",
            Self::Mentions => "Mentions",
            Self::ReadyFyi => "Ready & FYI",
            Self::Background => "Background",
        }
    }
}

/// Unified row model for Board view (grouped In Progress / Pending / Done with parent-child order).
#[derive(Clone, Debug)]
pub enum BoardRow {
    SectionHeader { label: String, count: usize },
    TaskRow { task_idx: usize, is_subtask: bool },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JumpTarget {
    Project(String),
    View(ActiveView),
    Task(String),
    Question(String),
    Decision(String),
    Artifact(String),
    Thread(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickJumpEntry {
    pub kind: String,
    pub label: String,
    pub detail: String,
    pub target: JumpTarget,
}

/// A room or thread the TUI just created, selected once a snapshot contains it (#164).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreatedEntity {
    Room {
        project_id: String,
        room_id: String,
    },
    Thread {
        project_id: String,
        room_id: String,
        thread_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposerKind {
    RoomReply {
        thread_id: String,
        thread_title: String,
    },
    EntityReply {
        entity_kind: EntityKind,
        entity_id: String,
        label: String,
    },
    AnswerQuestion {
        question_id: String,
        code: String,
        title: String,
    },
    NewTask,
    StallTask {
        task_id: String,
        code: String,
    },
    PauseProject,
    /// New thread in a real room; the title is all the API needs (#164).
    NewThread {
        room_id: String,
        room_label: String,
    },
    /// New room: the user types a name, the slug is derived from it (#164).
    NewRoom,
    /// New subtask of a Board task (#162).
    NewSubtask {
        parent_id: String,
        parent_code: String,
    },
    /// Edit a task's title and body (#162); `priority` is the task's current one.
    EditTask {
        task_id: String,
        code: String,
        priority: u8,
    },
    /// Reason for cancelling a task; a confirm follows (#162).
    CancelTask {
        task_id: String,
        code: String,
    },
    /// Reason for retiring a question; a confirm follows (#162).
    RetireQuestion {
        question_id: String,
        code: String,
        title: String,
    },
    /// Local Board filter (`f`): status, `@assignee`, `p0`..`p3` and text words (#162).
    BoardFilter,
    /// Record a decision, optionally superseding `(id, code)` of an older one (#162).
    NewDecision {
        supersedes: Option<(String, String)>,
    },
}

impl ComposerKind {
    pub fn title(&self) -> String {
        match self {
            Self::RoomReply { thread_title, .. } => format!("Reply in \"{thread_title}\""),
            Self::EntityReply { label, .. } => format!("Chat on {label}"),
            Self::AnswerQuestion { code, .. } => format!("Answer {code} (Human Step-Up)"),
            Self::NewTask => "Create New Task".into(),
            Self::StallTask { code, .. } => format!("Stall Task #{code}"),
            Self::PauseProject => "Pause Project (Emergency Brake)".into(),
            Self::NewThread { room_label, .. } => format!("New Thread in {room_label}"),
            Self::NewRoom => "Create Room".into(),
            Self::NewSubtask { parent_code, .. } => format!("New Subtask of #{parent_code}"),
            Self::EditTask { code, .. } => format!("Edit Task #{code}"),
            Self::CancelTask { code, .. } => format!("Cancel Task #{code}"),
            Self::RetireQuestion { code, .. } => format!("Retire {code}"),
            Self::BoardFilter => "Filter Board".into(),
            Self::NewDecision { supersedes: None } => "Record Decision".into(),
            Self::NewDecision {
                supersedes: Some((_, code)),
            } => format!("Supersede {code}"),
        }
    }

    /// Composers with a second, multi-line Body field (#162).
    pub fn has_body(&self) -> bool {
        matches!(
            self,
            Self::NewTask
                | Self::NewSubtask { .. }
                | Self::EditTask { .. }
                | Self::NewDecision { .. }
        )
    }

    /// Composers where Tab cycles the P0..P3 priority.
    pub fn has_priority(&self) -> bool {
        matches!(
            self,
            Self::NewTask | Self::NewSubtask { .. } | Self::EditTask { .. }
        )
    }

    /// Composers that apply locally and never send anything.
    pub fn is_local(&self) -> bool {
        matches!(self, Self::BoardFilter)
    }

    /// Messages and answers may span lines (Alt+Enter / Ctrl+J, pastes); titles, names and
    /// reasons are one line, so pasted newlines become spaces (#158).
    pub fn allows_newlines(&self) -> bool {
        matches!(
            self,
            Self::RoomReply { .. } | Self::EntityReply { .. } | Self::AnswerQuestion { .. }
        )
    }

    pub fn placeholder(&self) -> &'static str {
        match self {
            Self::RoomReply { .. } | Self::EntityReply { .. } => {
                "Type message... (@coordinator, @all supported)"
            }
            Self::AnswerQuestion { .. } => "Enter your decision / answer summary...",
            Self::NewTask => "Task title (Tab toggles P0..P3 priority)...",
            Self::StallTask { .. } => "Stall reason or Q#...",
            Self::PauseProject => "Optional pause reason...",
            Self::NewThread { .. } => "Thread title...",
            Self::NewRoom => "Room name (e.g. Release Planning)...",
            Self::NewSubtask { .. } => "Subtask title (Tab cycles P0..P3)...",
            Self::EditTask { .. } => "Task title...",
            Self::CancelTask { .. } => "Why cancel it (e.g. duplicate of #12)...",
            Self::RetireQuestion { .. } => "Why retire it (e.g. no longer relevant)...",
            Self::BoardFilter => "e.g. stalled @claude p1 login  (empty clears)",
            Self::NewDecision { .. } => "Decision title...",
        }
    }
}

/// The second field of the task / decision composers (#162). `↓` from the title moves into
/// the body, `↑` from its first line moves back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ComposerForm {
    pub body: TextInput,
    pub body_focused: bool,
    /// Where a new task goes, an index into [`TuiApp::task_targets`] (`0`: nowhere); Ctrl+T
    /// cycles it.
    pub target: usize,
}

/// An epic or milestone a new task can be filed under (#162).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskTarget {
    pub label: String,
    pub epic_id: Option<String>,
    pub milestone_id: Option<String>,
}

/// What a confirm prompt says (#162).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmPrompt {
    pub title: String,
    pub lines: Vec<String>,
    /// What Enter / `y` does, e.g. "archive".
    pub confirm_label: String,
}

/// A row of the approvals overlay (`V`, #162).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApprovalRow {
    /// `approval.requested` gate: a human signs off on an entity (web "Human Approval Gate").
    Gate {
        item_id: String,
        entity_kind: EntityKind,
        entity_id: String,
        label: String,
        title: String,
    },
    /// An agent paused on a tool permission prompt; it is answered in the agent's terminal.
    Agent {
        handle: String,
        summary: String,
        since_ms: Option<i64>,
        task_id: Option<String>,
        /// The owner's `agent.awaiting_approval` alert, which `d` dismisses.
        alert_item_id: Option<String>,
    },
}

/// Sort order of the Board's In Progress / Pending groups (`o` cycles, #162).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BoardSort {
    #[default]
    Priority,
    Updated,
    Number,
}

impl BoardSort {
    pub fn next(self) -> Self {
        match self {
            Self::Priority => Self::Updated,
            Self::Updated => Self::Number,
            Self::Number => Self::Priority,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Priority => "priority",
            Self::Updated => "updated",
            Self::Number => "number",
        }
    }
}

/// Local Board filter (`f`, #162). Words are ANDed: a status (`stalled`, `review`,
/// `status:done`...), `@assignee` (handle substring), `p0`..`p3`, or text matched against the
/// task's code and title.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BoardFilter {
    pub raw: String,
    pub statuses: Vec<TaskStatus>,
    pub assignee: Option<String>,
    pub priority: Option<u8>,
    pub words: Vec<String>,
}

impl BoardFilter {
    /// `None` for an empty query (no filter).
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = collapse_whitespace(raw);
        if raw.is_empty() {
            return None;
        }
        let mut f = Self {
            raw: raw.clone(),
            ..Self::default()
        };
        for word in raw.split(' ') {
            let lower = word.to_lowercase();
            let status_word = lower
                .strip_prefix("status:")
                .or_else(|| lower.strip_prefix("s:"))
                .unwrap_or(&lower);
            if let Some(status) = parse_status_word(status_word) {
                f.statuses.push(status);
            } else if let Some(handle) = lower.strip_prefix('@').filter(|h| !h.is_empty()) {
                f.assignee = Some(handle.to_string());
            } else if let Some(p) = lower
                .strip_prefix('p')
                .and_then(|n| n.parse::<u8>().ok())
                .filter(|p| *p <= 3)
            {
                f.priority = Some(p);
            } else {
                f.words.push(lower);
            }
        }
        Some(f)
    }

    pub fn matches(&self, snap: &TuiSnapshot, t: &Task) -> bool {
        if !self.statuses.is_empty() && !self.statuses.contains(&t.status) {
            return false;
        }
        if self.priority.is_some_and(|p| p != t.priority) {
            return false;
        }
        if let Some(want) = &self.assignee {
            let assignee = t
                .assignee_principal_id
                .as_ref()
                .map(|p| snap.resolve_handle(&p.0).to_lowercase());
            if !assignee.is_some_and(|h| h.contains(want.as_str())) {
                return false;
            }
        }
        let haystack = format!("#{} {}", t.code, t.title).to_lowercase();
        self.words.iter().all(|w| haystack.contains(w.as_str()))
    }
}

fn parse_status_word(word: &str) -> Option<TaskStatus> {
    Some(match word {
        "defined" | "todo" | "pending" => TaskStatus::Defined,
        "in_progress" | "progress" | "active" | "started" => TaskStatus::InProgress,
        "in_review" | "review" => TaskStatus::InReview,
        "stalled" | "blocked" => TaskStatus::Stalled,
        "done" => TaskStatus::Done,
        "cancelled" | "canceled" => TaskStatus::Cancelled,
        "failed" => TaskStatus::Failed,
        _ => return None,
    })
}

/// A question's pick history (`GET /questions/{id}/picks`) as of `version` (#162).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickHistory {
    pub question_id: String,
    pub version: i64,
    /// `None` while loading.
    pub entries: Option<Vec<PickHistoryEntry>>,
}

/// The text field Ctrl+G hands to `$VISUAL` / `$EDITOR` (#162).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorTarget {
    /// A docked reply box draft (`InlineReplyTarget::key`).
    Reply { draft_key: String },
    /// The open composer's focused field.
    Composer,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum OverlayState {
    #[default]
    None,
    QuickJump {
        query: TextInput,
        results: Vec<QuickJumpEntry>,
        selected: usize,
        loading: bool,
    },
    Help,
    ServerSwitcher {
        selected: usize,
    },
    Composer {
        kind: ComposerKind,
        input: TextInput,
        priority: u8,
        hint: String,
        /// The submitted action while the engine works on it ("Sending…"); the text is locked
        /// and Enter can't send twice (#158).
        pending: Option<ActionId>,
        /// One-line reason the last send failed; the typed text is kept (#158).
        error: Option<String>,
        /// Body and task target of the task / decision composers (#162).
        form: Option<ComposerForm>,
    },
    /// Yes / no before an irreversible action (#162): Enter or `y` sends `action`, Esc or `n`
    /// goes back to `back` (the composer that collected its text, or the picker it came from).
    Confirm {
        prompt: ConfirmPrompt,
        action: Box<TuiAction>,
        back: Option<Box<OverlayState>>,
    },
    /// Pending approval gates and agents waiting on a permission prompt (`V`, #162).
    Approvals {
        selected: usize,
    },
    /// Explicit confirmation modal before accepting a question's recommended pick (#163).
    /// Only `Enter` confirms (never `y`), preventing double-tap / key-repeat cascades.
    ConfirmAcceptPick {
        question_id: String,
        code: String,
        title: String,
        pick: String,
        sure: Option<u8>,
    },
    HumanStepUp {
        action_hint: String,
        user_code: String,
        verification_uri: String,
        error: Option<String>,
    },
}

impl OverlayState {
    /// A fresh, empty composer modal.
    pub fn composer(kind: ComposerKind, priority: u8, hint: impl Into<String>) -> Self {
        let form = kind.has_body().then(ComposerForm::default);
        Self::Composer {
            kind,
            input: TextInput::default(),
            priority,
            hint: hint.into(),
            pending: None,
            error: None,
            form,
        }
    }

    /// A composer opened with `title` and `body` already typed (task edit, #162).
    pub fn composer_with(
        kind: ComposerKind,
        priority: u8,
        hint: impl Into<String>,
        title: &str,
        body: &str,
    ) -> Self {
        let mut overlay = Self::composer(kind, priority, hint);
        if let Self::Composer { input, form, .. } = &mut overlay {
            *input = TextInput::new(title);
            if let Some(form) = form {
                form.body = TextInput::new(body);
            }
        }
        overlay
    }

    /// A confirm prompt for `action` (#162).
    pub fn confirm(
        title: impl Into<String>,
        lines: Vec<String>,
        confirm_label: impl Into<String>,
        action: TuiAction,
        back: Option<OverlayState>,
    ) -> Self {
        Self::Confirm {
            prompt: ConfirmPrompt {
                title: title.into(),
                lines,
                confirm_label: confirm_label.into(),
            },
            action: Box::new(action),
            back: back.map(Box::new),
        }
    }
}

/// Where a submitted draft lives until the engine reports on it (#158).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendOrigin {
    /// Docked reply box draft (`InlineReplyTarget::key`); cleared only on success.
    Reply { draft_key: String },
    /// Composer modal as it was submitted, restored with the error if the send fails.
    Composer(Box<OverlayState>),
}

/// A reply / composer send the engine hasn't answered yet (#158).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSend {
    pub action_id: ActionId,
    pub origin: SendOrigin,
    /// The engine routed it to a browser step-up that hasn't finished.
    pub awaiting_step_up: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InlineReplyTarget {
    Thread {
        thread_id: String,
        label: String,
    },
    Entity {
        entity_kind: EntityKind,
        entity_id: String,
        label: String,
    },
}

impl InlineReplyTarget {
    pub fn key(&self) -> String {
        match self {
            Self::Thread { thread_id, .. } => format!("thread:{thread_id}"),
            Self::Entity {
                entity_kind,
                entity_id,
                ..
            } => format!("{}:{entity_id}", entity_kind.as_str()),
        }
    }

    pub fn label(&self) -> &str {
        match self {
            Self::Thread { label, .. } | Self::Entity { label, .. } => label,
        }
    }
}

/// Docked reply box state rendered at the bottom of thread/discussion panes (#149).
/// Single-line by default (`Enter` sends); multiline via `Ctrl+O` / `Alt+Enter` / `Ctrl+J`, where
/// `Enter` adds a line and `Ctrl+S` sends (#158).
#[derive(Clone, Debug, Default)]
pub struct InlineComposer {
    pub focused: bool,
    pub multiline: bool,
    /// One draft per reply target key, each with its own cursor.
    pub drafts: HashMap<String, TextInput>,
    /// `(draft key, one-line message)` of the last failed send, shown on that reply box.
    pub error: Option<(String, String)>,
    /// Highlighted row of the `@mention` list (#161).
    pub mention_selected: usize,
    /// Start of the `@mention` whose list Esc closed; it stays closed until that mention ends.
    pub mention_dismissed: Option<usize>,
}

/// The `@mention` completion list open over the reply box (#161).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MentionPopup {
    /// Char range of the `@handle` token the completion replaces.
    pub start: usize,
    pub end: usize,
    /// Matching handles, best first (no `@`).
    pub candidates: Vec<String>,
    pub selected: usize,
}

/// Most handles the `@mention` list shows.
pub const MENTION_LIST_MAX: usize = 6;

impl InlineComposer {
    pub fn draft(&self, key: &str) -> &str {
        self.drafts.get(key).map_or("", TextInput::as_str)
    }

    pub fn input(&self, key: &str) -> Option<&TextInput> {
        self.drafts.get(key)
    }

    pub fn input_mut(&mut self, key: &str) -> &mut TextInput {
        self.drafts.entry(key.to_string()).or_default()
    }

    pub fn focus_for(&mut self, key: &str) {
        self.focused = true;
        if self.draft(key).contains('\n') {
            self.multiline = true;
        }
    }

    pub fn error_for(&self, key: &str) -> Option<&str> {
        self.error
            .as_ref()
            .filter(|(k, _)| k == key)
            .map(|(_, msg)| msg.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClickTarget {
    SelectServer(usize),
    SelectProject(usize),
    SelectView(ActiveView),
    SelectListRow(usize),
    SelectSecondaryRow(usize),
    SelectBoardInspectorTab(BoardInspectorTab),
    SelectInboxTier(InboxTierTab),
    SelectRoom(usize),
    SelectThread(usize),
    FocusInlineComposer,
    ToggleInlineMultiline,
    ToggleSidebar,
    OpenQuickJump,
    OpenServerSwitcher,
    OpenHelp,
    TriggerHumanLogin,
    CloseOverlay,
    QuickJumpRow(usize),
    /// The "↓ N newer" pill of a scrolled-up chat pane (#161).
    JumpToNewest,
    /// A pane's background (below its rows): wheel scrolls it, a click focuses it (#161).
    Pane(FocusZone),
    /// A row of the `@mention` list: completes that handle (#161).
    MentionCandidate(usize),
}

/// Thumb-only scrollbar drawn over a pane border once every pane is drawn, so a shared wall
/// drawn later can't cover it (#161). `track` is the border span beside the scrolled rows;
/// `offset` is the first visible row out of `total`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BorderScrollbar {
    pub track: Rect,
    pub total: usize,
    pub viewport: usize,
    pub offset: usize,
    pub focused: bool,
}

/// The open chat pane as of the last frame, to count messages that arrived while the user was
/// scrolled up and keep their reading position (#161).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatMark {
    /// Reply target key of the chat (`thread:<id>`, `task:<id>`).
    pub key: String,
    /// Messages the user has seen at the bottom.
    pub seen: usize,
    pub msgs: usize,
    pub lines: usize,
}

#[derive(Clone, Debug)]
pub struct ClickRegion {
    pub area: Rect,
    pub target: ClickTarget,
}

// ---------------------------------------------------------------------------
// Core TUI Application State
// ---------------------------------------------------------------------------

pub const ENTITY_THREADS_VIRTUAL_ID: &str = "__entities__";

/// Narrowest terminal that still draws the project sidebar next to the view.
pub const SIDEBAR_MIN_TOTAL_WIDTH: u16 = 72;

/// Below this width the sidebar collapses on its own and a one-line view bar replaces it (#161).
pub const SIDEBAR_AUTO_COLLAPSE_WIDTH: u16 = 116;

/// A list whose selection stays on the same item, by id, when its rows change (#172).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelectableList {
    Board,
    Inbox,
    Rooms,
    Threads,
    Decisions,
    Timeline,
    Party,
    Artifacts,
}

impl SelectableList {
    /// In re-selection order: a room before its threads.
    const ALL: [Self; 8] = [
        Self::Board,
        Self::Inbox,
        Self::Rooms,
        Self::Threads,
        Self::Decisions,
        Self::Timeline,
        Self::Party,
        Self::Artifacts,
    ];
}

pub struct TuiApp {
    pub servers: Vec<TuiServerInfo>,
    pub active_server_idx: usize,
    pub projects: Vec<TuiProjectSummary>,
    pub active_project_id: Option<String>,
    pub sidebar_open: bool,
    pub sidebar_project_idx: usize,

    pub active_view: ActiveView,
    pub focus: FocusZone,
    pub show_all: bool,
    /// Active colour preset (#165); `T` cycles it and the renderer applies it each frame.
    pub theme: super::theme::Preset,

    pub snapshot: Option<TuiSnapshot>,
    pub sse_status: SseStatus,
    pub last_error: Option<String>,
    pub status_banner: Option<(String, i64)>,

    // Per-view selection states
    pub board_state: ListState,
    pub board_inspector_tab: BoardInspectorTab,
    pub inbox_tier: InboxTierTab,
    pub inbox_state: ListState,
    pub room_idx: usize,
    pub thread_state: ListState,
    pub decision_state: ListState,
    pub artifact_state: ListState,
    pub artifact_kind_filter: ArtifactKindFilter,
    pub timeline_state: ListState,
    pub party_state: ListState,
    pub inspector_scroll: u16,
    /// Last terminal size seen (`None` until the first draw / resize). Decides which panes are
    /// drawn, so focus never rests on one that isn't (#159).
    pub viewport: Option<(u16, u16)>,
    /// Set by the renderer when it drew the docked reply box this frame (#159).
    pub inline_dock_drawn: bool,

    // Lazy-loaded detail caches
    pub active_capsule_task_id: Option<String>,
    pub active_capsule: Option<ContextCapsule>,
    pub active_thread_id: Option<String>,
    pub active_thread_messages: Vec<Message>,
    pub active_thread_subs: Vec<ThreadSubscription>,
    pub active_entity_key: Option<String>,
    pub active_entity_thread_id: Option<String>,
    pub active_entity_messages: Vec<Message>,
    pub last_search_hits: Vec<SearchHit>,

    pub overlay: OverlayState,
    /// First row shown in a scrollable overlay (Help); the renderer clamps it (#161).
    pub overlay_scroll: u16,
    pub inline_composer: InlineComposer,
    /// Question IDs whose `AnswerQuestion` request is currently in flight (#163).
    pub pending_question_ids: HashSet<String>,
    /// Reply / composer sends awaiting the engine's verdict; drafts stay until success (#158).
    pub pending_sends: Vec<PendingSend>,
    /// Where the focused text input wants the terminal cursor this frame (#158).
    pub text_cursor: Option<(u16, u16)>,
    /// Room / thread created by this TUI, selected when the next snapshot contains it (#164).
    pub pending_select: Option<CreatedEntity>,
    pub click_regions: Vec<ClickRegion>,
    /// Scrollbars queued by this frame's panes, drawn last (#161).
    pub scrollbars: Vec<BorderScrollbar>,
    pub chat_mark: Option<ChatMark>,
    /// Newer messages below a scrolled-up chat this frame; `G` jumps to them (#161).
    pub chat_newer: usize,
    /// Index of the message at the bottom of the chat drawn this frame; `Y` copies it (#161).
    pub chat_bottom_msg: Option<usize>,
    /// Whether the TUI wants mouse events; `M` hands the mouse back to the terminal (#161).
    pub mouse_capture: bool,
    /// Text `Y` copied, written to the terminal as OSC 52 by the event loop (#161).
    pub clipboard: Option<String>,
    /// Local Board filter (`f`) and sort (`o`) (#162).
    pub board_filter: Option<BoardFilter>,
    pub board_sort: BoardSort,
    /// Pick history of the selected question (#162).
    pub pick_history: Option<PickHistory>,
    /// Field Ctrl+G asked to edit in `$VISUAL` / `$EDITOR`; the event loop runs the editor
    /// (#162).
    pub editor_request: Option<EditorTarget>,
    pub now_ms_override: Option<i64>,
    pub should_quit: bool,
}

impl TuiApp {
    pub fn new(show_all: bool) -> Self {
        Self {
            servers: Vec::new(),
            active_server_idx: 0,
            projects: Vec::new(),
            active_project_id: None,
            sidebar_open: true,
            sidebar_project_idx: 0,
            active_view: ActiveView::Board,
            focus: FocusZone::MainList,
            show_all,
            theme: super::theme::Preset::TerminalDefault,
            snapshot: None,
            sse_status: SseStatus::Connecting,
            last_error: None,
            status_banner: None,
            board_state: ListState::default(),
            board_inspector_tab: BoardInspectorTab::Details,
            inbox_tier: InboxTierTab::Blocking,
            inbox_state: ListState::default(),
            room_idx: 0,
            thread_state: ListState::default(),
            decision_state: ListState::default(),
            artifact_state: ListState::default(),
            artifact_kind_filter: ArtifactKindFilter::All,
            timeline_state: ListState::default(),
            party_state: ListState::default(),
            inspector_scroll: 0,
            viewport: None,
            inline_dock_drawn: false,
            active_capsule_task_id: None,
            active_capsule: None,
            active_thread_id: None,
            active_thread_messages: Vec::new(),
            active_thread_subs: Vec::new(),
            active_entity_key: None,
            active_entity_thread_id: None,
            active_entity_messages: Vec::new(),
            last_search_hits: Vec::new(),
            overlay: OverlayState::None,
            overlay_scroll: 0,
            inline_composer: InlineComposer::default(),
            pending_question_ids: HashSet::new(),
            pending_sends: Vec::new(),
            text_cursor: None,
            pending_select: None,
            click_regions: Vec::new(),
            scrollbars: Vec::new(),
            chat_mark: None,
            chat_newer: 0,
            chat_bottom_msg: None,
            mouse_capture: true,
            clipboard: None,
            board_filter: None,
            board_sort: BoardSort::Priority,
            pick_history: None,
            editor_request: None,
            now_ms_override: None,
            should_quit: false,
        }
    }

    pub fn now_ms(&self) -> i64 {
        self.now_ms_override.unwrap_or_else(clock::now_ms)
    }

    pub fn active_server(&self) -> Option<&TuiServerInfo> {
        self.servers.get(self.active_server_idx)
    }

    pub fn active_human_handle(&self) -> Option<&str> {
        self.active_server().and_then(|s| s.human_handle.as_deref())
    }

    pub fn project_title(&self) -> String {
        if let Some(ref snap) = self.snapshot {
            return snap.project.name.clone();
        }
        if let Some(ref pid) = self.active_project_id
            && let Some(p) = self.projects.iter().find(|p| p.project.id.0 == *pid)
        {
            return p.project.name.clone();
        }
        "No project selected".to_string()
    }

    pub fn set_status(&mut self, msg: impl Into<String>) {
        self.status_banner = Some((msg.into(), self.now_ms()));
    }

    /// The `@mention` list for the focused reply box, when a handle is being typed that matches
    /// someone and Esc hasn't closed the list for it (#161).
    pub fn mention_popup(&self) -> Option<MentionPopup> {
        if !self.inline_composer.focused {
            return None;
        }
        let key = self.active_inline_reply_target()?.key();
        if self.reply_sending(&key) {
            return None;
        }
        let (start, end, query) = self.inline_composer.input(&key)?.mention_at_cursor()?;
        if self.inline_composer.mention_dismissed == Some(start) {
            return None;
        }
        let candidates = self.mention_candidates(&query);
        let last = candidates.len().checked_sub(1)?;
        Some(MentionPopup {
            start,
            end,
            selected: self.inline_composer.mention_selected.min(last),
            candidates,
        })
    }

    /// Handles matching `query` (case-insensitive) among the snapshot's principals, project
    /// members and agents: handles starting with it first, then ones with a `/`-segment
    /// starting with it, then any containing it; alphabetical within each.
    pub fn mention_candidates(&self, query: &str) -> Vec<String> {
        let Some(snap) = self.snapshot.as_ref() else {
            return Vec::new();
        };
        let q = query.to_lowercase();
        let mut handles: Vec<&str> = snap
            .member_handles
            .values()
            .map(String::as_str)
            .chain(snap.agents.iter().map(|a| a.agent.handle.as_str()))
            .map(|h| h.trim_start_matches('@'))
            .filter(|h| !h.is_empty())
            .collect();
        handles.sort_unstable();
        handles.dedup();
        let rank = |h: &str| {
            let h = h.to_lowercase();
            if h.starts_with(&q) {
                Some(0)
            } else if h.split('/').any(|seg| seg.starts_with(&q)) {
                Some(1)
            } else if h.contains(&q) {
                Some(2)
            } else {
                None
            }
        };
        let mut ranked: Vec<(u8, &str)> = handles
            .into_iter()
            .filter_map(|h| rank(h).map(|r| (r, h)))
            .collect();
        ranked.sort();
        ranked
            .into_iter()
            .take(MENTION_LIST_MAX)
            .map(|(_, h)| h.to_string())
            .collect()
    }

    /// True while the reply drafted under `draft_key` is being sent (#158).
    pub fn reply_sending(&self, draft_key: &str) -> bool {
        self.pending_sends
            .iter()
            .any(|p| matches!(&p.origin, SendOrigin::Reply { draft_key: k } if k == draft_key))
    }

    pub fn register_click(&mut self, area: Rect, target: ClickTarget) {
        if area.width > 0 && area.height > 0 {
            self.click_regions.push(ClickRegion { area, target });
        }
    }

    /// Record the terminal size and move focus off any pane that is no longer drawn (#159).
    ///
    /// The sidebar follows the width (#161): a resize that crosses
    /// [`SIDEBAR_AUTO_COLLAPSE_WIDTH`] opens or collapses it, while a resize that stays on the
    /// same side keeps whatever `b` chose last. Before the first size is known it counts as wide.
    pub fn set_viewport(&mut self, width: u16, height: u16) {
        let wide = |w: u16| w >= SIDEBAR_AUTO_COLLAPSE_WIDTH;
        let was_wide = self.viewport.is_none_or(|(w, _)| wide(w));
        if wide(width) != was_wide {
            self.sidebar_open = wide(width);
        }
        self.viewport = Some((width, height));
        self.ensure_focus_visible();
    }

    /// The sidebar is drawn only when open *and* the terminal is wide enough for it.
    pub fn sidebar_visible(&self) -> bool {
        self.sidebar_open
            && self
                .viewport
                .is_none_or(|(w, _)| w >= SIDEBAR_MIN_TOTAL_WIDTH)
    }

    /// Focusable columns of the current view, left to right, as currently drawn (#159).
    pub fn focus_zones(&self) -> Vec<FocusZone> {
        let mut zones = Vec::with_capacity(4);
        if self.sidebar_visible() {
            zones.push(FocusZone::SidebarProjects);
        }
        if self.active_view == ActiveView::Rooms {
            zones.push(FocusZone::RoomsList);
        }
        zones.push(FocusZone::MainList);
        if self.active_view.has_inspector() {
            zones.push(FocusZone::MainSecondary);
        }
        zones
    }

    /// Never leave focus on a pane the current view / terminal size doesn't draw.
    pub fn ensure_focus_visible(&mut self) {
        if !self.focus_zones().contains(&self.focus) {
            self.focus = FocusZone::MainList;
        }
    }

    /// Identity of the item shown in the current view's inspector, so its scroll position can be
    /// reset when a different task / question / decision / thread is selected (#159).
    pub fn selected_item_key(&self) -> Option<String> {
        let id = match self.active_view {
            ActiveView::Overview => None,
            ActiveView::Board => self.selected_task().map(|t| t.id.0.clone()),
            ActiveView::Inbox if self.inbox_tier == InboxTierTab::Blocking => {
                self.selected_question().map(|q| q.id.0.clone())
            }
            ActiveView::Inbox => self.inbox_state.selected().and_then(|i| {
                self.inbox_items_for_active_tier()
                    .get(i)
                    .map(|it| it.id.clone())
            }),
            ActiveView::Rooms => self.selected_thread().map(|t| t.id.0.clone()),
            ActiveView::Decisions => self.selected_decision().map(|d| d.id.0.clone()),
            ActiveView::Artifacts => self.selected_artifact().map(|a| a.artifact.id.0.clone()),
            ActiveView::Timeline => self.timeline_state.selected().and_then(|i| {
                self.snapshot
                    .as_ref()
                    .and_then(|s| s.events.get(i).map(|e| e.id.0.clone()))
            }),
            ActiveView::Party => self.party_state.selected().and_then(|i| {
                self.snapshot
                    .as_ref()
                    .and_then(|s| s.agents.get(i).map(|a| a.agent.principal_id.0.clone()))
            }),
        }?;
        Some(format!("{}:{id}", self.active_view.label()))
    }

    /// Start the inspector at the top (or the newest message) when the selection moved on.
    pub fn reset_scroll_if_selection_changed(&mut self, before: Option<&str>) {
        if self.selected_item_key().as_deref() != before {
            self.inspector_scroll = 0;
        }
    }

    /// Whether `(col, row)` lies anywhere in the pane registered as [`ClickTarget::Pane`]`(zone)`
    /// this frame, even over one of its rows (#161).
    pub fn over_pane(&self, col: u16, row: u16, zone: FocusZone) -> bool {
        self.click_regions.iter().any(|r| {
            r.target == ClickTarget::Pane(zone)
                && col >= r.area.x
                && col < r.area.x.saturating_add(r.area.width)
                && row >= r.area.y
                && row < r.area.y.saturating_add(r.area.height)
        })
    }

    pub fn hit_test(&self, col: u16, row: u16) -> Option<ClickTarget> {
        // Reverse order so top-most overlays win over background panes.
        for r in self.click_regions.iter().rev() {
            if col >= r.area.x
                && col < r.area.x.saturating_add(r.area.width)
                && row >= r.area.y
                && row < r.area.y.saturating_add(r.area.height)
            {
                return Some(r.target.clone());
            }
        }
        None
    }

    pub fn apply_snapshot(&mut self, snap: TuiSnapshot) {
        // The sidebar cursor moves to the active project only when that changes: a refresh of
        // the same project leaves it on the project the user moved it to (#172).
        let project_changed = self
            .snapshot
            .as_ref()
            .is_none_or(|prev| prev.project.id != snap.project.id);
        self.active_project_id = Some(snap.project.id.0.clone());
        if project_changed
            && let Some(idx) = self
                .projects
                .iter()
                .position(|p| p.project.id == snap.project.id)
        {
            self.sidebar_project_idx = idx;
        }
        self.pending_question_ids.retain(|qid| {
            snap.questions
                .iter()
                .any(|q| q.id.0 == *qid && q.state == QuestionState::Open)
        });
        // Lists are selected by index, but a snapshot can list a new item above the selected one
        // (a newer question or task, a thread re-sorted by its latest message). Remember each
        // selection by id and re-select it, or the pane and what `c` / `y` / `a` act on silently
        // switch to another item (#168, #172).
        let prev_ids = self.selected_ids(&SelectableList::ALL);
        let prev_item = self.selected_item_key();
        self.snapshot = Some(snap);
        self.last_error = None;
        self.reselect_by_id(&prev_ids);
        self.apply_pending_select();
        self.clamp_all_selections();
        self.reset_scroll_if_selection_changed(prev_item.as_deref());
    }

    /// Stable ids of `list`'s rows in display order; `None` marks a row that can't be selected
    /// (a Board section header). Empty until the first snapshot (#172).
    fn list_row_ids(&self, list: SelectableList) -> Vec<Option<String>> {
        let Some(snap) = self.snapshot.as_ref() else {
            return Vec::new();
        };
        match list {
            SelectableList::Board => self
                .board_rows()
                .iter()
                .map(|row| match row {
                    BoardRow::TaskRow { task_idx, .. } => {
                        snap.tasks.get(*task_idx).map(|t| t.id.0.clone())
                    }
                    BoardRow::SectionHeader { .. } => None,
                })
                .collect(),
            // Blocking lists the open questions (`selected_question`); the other tiers list
            // inbox items (`inbox_items_for_active_tier`).
            SelectableList::Inbox if self.inbox_tier == InboxTierTab::Blocking => self
                .open_questions()
                .iter()
                .map(|q| Some(q.id.0.clone()))
                .collect(),
            SelectableList::Inbox => self
                .inbox_items_for_active_tier()
                .iter()
                .map(|i| Some(i.id.clone()))
                .collect(),
            SelectableList::Rooms => self
                .room_entries()
                .into_iter()
                .map(|(id, _, _)| Some(id))
                .collect(),
            SelectableList::Threads => self
                .visible_threads()
                .iter()
                .map(|t| Some(t.id.0.clone()))
                .collect(),
            SelectableList::Decisions => self
                .visible_decisions()
                .iter()
                .map(|d| Some(d.id.0.clone()))
                .collect(),
            SelectableList::Artifacts => self
                .visible_artifacts()
                .iter()
                .map(|a| Some(a.artifact.id.0.clone()))
                .collect(),
            SelectableList::Timeline => snap.events.iter().map(|e| Some(e.id.0.clone())).collect(),
            SelectableList::Party => snap
                .agents
                .iter()
                .map(|a| Some(a.agent.principal_id.0.clone()))
                .collect(),
        }
    }

    fn list_cursor(&self, list: SelectableList) -> Option<usize> {
        match list {
            SelectableList::Board => self.board_state.selected(),
            SelectableList::Inbox => self.inbox_state.selected(),
            SelectableList::Rooms => Some(self.room_idx),
            SelectableList::Threads => self.thread_state.selected(),
            SelectableList::Decisions => self.decision_state.selected(),
            SelectableList::Artifacts => self.artifact_state.selected(),
            SelectableList::Timeline => self.timeline_state.selected(),
            SelectableList::Party => self.party_state.selected(),
        }
    }

    fn set_list_cursor(&mut self, list: SelectableList, idx: usize) {
        match list {
            SelectableList::Board => self.board_state.select(Some(idx)),
            SelectableList::Inbox => self.inbox_state.select(Some(idx)),
            SelectableList::Rooms => self.room_idx = idx,
            SelectableList::Threads => self.thread_state.select(Some(idx)),
            SelectableList::Decisions => self.decision_state.select(Some(idx)),
            SelectableList::Artifacts => self.artifact_state.select(Some(idx)),
            SelectableList::Timeline => self.timeline_state.select(Some(idx)),
            SelectableList::Party => self.party_state.select(Some(idx)),
        }
    }

    /// Flip show-all (`A`) keeping every list on the item it had selected: revealing done
    /// tasks can insert rows above the selection (#172).
    pub fn toggle_show_all(&mut self) {
        self.change_lists(|app| app.show_all = !app.show_all);
    }

    /// Apply `change` to what the lists show (show-all, the Board filter or sort) keeping every
    /// list on the item it had selected (#172, #162).
    pub fn change_lists(&mut self, change: impl FnOnce(&mut Self)) {
        let before = self.selected_item_key();
        let ids = self.selected_ids(&SelectableList::ALL);
        change(self);
        self.reselect_by_id(&ids);
        self.clamp_all_selections();
        self.reset_scroll_if_selection_changed(before.as_deref());
    }

    /// The id of the selected item of each of `lists`, taken before the lists change (#172).
    fn selected_ids(&self, lists: &[SelectableList]) -> Vec<(SelectableList, String)> {
        lists
            .iter()
            .filter_map(|&list| {
                let idx = self.list_cursor(list)?;
                let id = self.list_row_ids(list).into_iter().nth(idx)??;
                Some((list, id))
            })
            .collect()
    }

    /// Point each list back at its remembered item, wherever that is listed now. A list whose
    /// item is gone keeps its index, which `clamp_all_selections` brings back in range (#172).
    fn reselect_by_id(&mut self, ids: &[(SelectableList, String)]) {
        for (list, id) in ids {
            if let Some(idx) = self
                .list_row_ids(*list)
                .iter()
                .position(|row| row.as_deref() == Some(id.as_str()))
            {
                self.set_list_cursor(*list, idx);
            }
        }
    }

    /// Select the room / thread this TUI just created once the snapshot contains it (#164):
    /// a new thread opens with its reply box focused for the first message, a new room gets the
    /// Rooms column. Honoured once; dropped when the snapshot is another project's.
    fn apply_pending_select(&mut self) {
        let Some(pending) = self.pending_select.clone() else {
            return;
        };
        let Some(snap_pid) = self.snapshot.as_ref().map(|s| s.project.id.0.clone()) else {
            return;
        };
        let (project_id, room_id, thread_id) = match &pending {
            CreatedEntity::Room {
                project_id,
                room_id,
            } => (project_id, room_id, None),
            CreatedEntity::Thread {
                project_id,
                room_id,
                thread_id,
            } => (project_id, room_id, Some(thread_id)),
        };
        if *project_id != snap_pid {
            self.pending_select = None;
            return;
        }
        let Some(ri) = self
            .room_entries()
            .iter()
            .position(|(id, _, _)| id == room_id)
        else {
            return;
        };
        let prev_room = self.room_idx;
        self.room_idx = ri;
        let thread_pos = match thread_id {
            None => Some(0),
            Some(tid) => {
                let Some(ti) = self.visible_threads().iter().position(|t| t.id.0 == *tid) else {
                    self.room_idx = prev_room;
                    return;
                };
                Some(ti)
            }
        };
        self.pending_select = None;
        self.thread_state.select(thread_pos);
        let undisturbed = self.active_view == ActiveView::Rooms
            && matches!(self.overlay, OverlayState::None)
            && !self.inline_composer.focused;
        if !undisturbed {
            return;
        }
        match thread_id {
            None => self.focus = FocusZone::RoomsList,
            Some(tid) => {
                self.focus = FocusZone::MainSecondary;
                self.inline_composer.focus_for(&format!("thread:{tid}"));
            }
        }
    }

    pub fn blocking_badge_count(&self) -> usize {
        let Some(ref snap) = self.snapshot else {
            return 0;
        };
        let open_qs = snap
            .questions
            .iter()
            .filter(|q| q.state == QuestionState::Open)
            .count();
        let blocking_items = snap
            .inbox
            .blocking
            .iter()
            .filter(|i| !is_mention_item(i))
            .count();
        blocking_items.max(open_qs)
    }

    /// Unacked `message.mention` items across all delivery tiers.
    pub fn mention_count(&self) -> usize {
        self.snapshot.as_ref().map_or(0, |snap| {
            snap.inbox
                .blocking
                .iter()
                .chain(&snap.inbox.ready_fyi)
                .chain(&snap.inbox.background)
                .filter(|i| is_mention_item(i))
                .count()
        })
    }

    pub fn awaiting_approval_count(&self) -> usize {
        let Some(ref snap) = self.snapshot else {
            return 0;
        };
        snap.agents
            .iter()
            .filter(|a| {
                a.telemetry.as_ref().map(|t| t.presence_state)
                    == Some(PresenceState::AwaitingApproval)
            })
            .count()
    }

    pub fn visible_tasks(&self) -> Vec<(usize, &Task)> {
        let Some(ref snap) = self.snapshot else {
            return Vec::new();
        };
        snap.tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                t.deleted_at_ms.is_none()
                    && (self.show_all
                        || !matches!(t.status, TaskStatus::Done | TaskStatus::Cancelled))
            })
            .collect()
    }

    /// Grouped rows for the Board view: In Progress (active/stalled/in_review) -> Pending -> Done.
    pub fn board_rows(&self) -> Vec<BoardRow> {
        let Some(ref snap) = self.snapshot else {
            return Vec::new();
        };
        let filter = self.board_filter.as_ref();
        let shown = |t: &Task| {
            t.deleted_at_ms.is_none()
                && (self.show_all || !matches!(t.status, TaskStatus::Done | TaskStatus::Cancelled))
                && filter.is_none_or(|f| f.matches(snap, t))
        };
        // Filtered (#162), a matching subtask whose parent doesn't match is listed on its own.
        let shown_ids: HashSet<&str> = if filter.is_some() {
            snap.tasks
                .iter()
                .filter(|t| shown(t))
                .map(|t| t.id.0.as_str())
                .collect()
        } else {
            HashSet::new()
        };
        let mut by_parent: HashMap<Option<&str>, Vec<(usize, &Task)>> = HashMap::new();
        for (idx, t) in snap.tasks.iter().enumerate() {
            if !shown(t) {
                continue;
            }
            let parent = t
                .parent_task_id
                .as_ref()
                .map(|p| p.0.as_str())
                .filter(|p| filter.is_none() || shown_ids.contains(p));
            by_parent.entry(parent).or_default().push((idx, t));
        }

        let top_level = by_parent.remove(&None).unwrap_or_default();
        let mut in_progress = Vec::new();
        let mut pending = Vec::new();
        let mut completed = Vec::new();

        for (idx, t) in top_level {
            let children = by_parent.get(&Some(t.id.0.as_str()));
            let child_active = children.is_some_and(|cs| {
                cs.iter().any(|(_, c)| {
                    matches!(
                        c.status,
                        TaskStatus::InProgress | TaskStatus::Stalled | TaskStatus::InReview
                    )
                })
            });
            match t.status {
                TaskStatus::InProgress | TaskStatus::Stalled | TaskStatus::InReview => {
                    in_progress.push((idx, t));
                }
                TaskStatus::Done | TaskStatus::Cancelled => completed.push((idx, t)),
                _ if child_active => in_progress.push((idx, t)),
                _ => pending.push((idx, t)),
            }
        }

        let sort = self.board_sort;
        let sort_group = |v: &mut Vec<(usize, &Task)>| {
            v.sort_by(|(_, a), (_, b)| match sort {
                BoardSort::Priority => a
                    .priority
                    .cmp(&b.priority)
                    .then_with(|| a.task_num.cmp(&b.task_num)),
                BoardSort::Updated => b
                    .updated_at_ms
                    .cmp(&a.updated_at_ms)
                    .then_with(|| a.task_num.cmp(&b.task_num)),
                BoardSort::Number => a
                    .task_num
                    .cmp(&b.task_num)
                    .then_with(|| a.sub_num.cmp(&b.sub_num)),
            });
        };
        sort_group(&mut in_progress);
        sort_group(&mut pending);
        completed.sort_by_key(|(_, a)| std::cmp::Reverse(a.updated_at_ms));

        let mut rows = Vec::new();
        let push_section =
            |rows: &mut Vec<BoardRow>,
             label: &str,
             items: Vec<(usize, &Task)>,
             by_parent: &HashMap<Option<&str>, Vec<(usize, &Task)>>| {
                if items.is_empty() {
                    return;
                }
                rows.push(BoardRow::SectionHeader {
                    label: label.to_string(),
                    count: items.len(),
                });
                for (idx, t) in items {
                    rows.push(BoardRow::TaskRow {
                        task_idx: idx,
                        is_subtask: false,
                    });
                    if let Some(children) = by_parent.get(&Some(t.id.0.as_str())) {
                        let mut sorted_children = children.clone();
                        sorted_children.sort_by_key(|(_, c)| c.sub_num.unwrap_or(0));
                        for (cidx, _) in sorted_children {
                            rows.push(BoardRow::TaskRow {
                                task_idx: cidx,
                                is_subtask: true,
                            });
                        }
                    }
                }
            };

        push_section(&mut rows, "IN PROGRESS", in_progress, &by_parent);
        push_section(&mut rows, "PENDING", pending, &by_parent);
        if self.show_all {
            push_section(&mut rows, "DONE / CANCELLED", completed, &by_parent);
        }
        rows
    }

    /// Epics, then milestones, a new task can be filed under; the first entry is "none"
    /// (#162). Closed ones are left out.
    pub fn task_targets(&self) -> Vec<TaskTarget> {
        let mut out = vec![TaskTarget {
            label: "none".into(),
            epic_id: None,
            milestone_id: None,
        }];
        let Some(snap) = self.snapshot.as_ref() else {
            return out;
        };
        out.extend(
            snap.epics
                .iter()
                .filter(|e| e.closed_at_ms.is_none())
                .map(|e| TaskTarget {
                    label: format!("E{} {}", e.num, e.title),
                    epic_id: Some(e.id.0.clone()),
                    milestone_id: None,
                }),
        );
        out.extend(
            snap.milestones
                .iter()
                .filter(|m| m.closed_at_ms.is_none())
                .map(|m| TaskTarget {
                    label: format!("MS{} {}", m.num, m.title),
                    epic_id: None,
                    milestone_id: Some(m.id.0.clone()),
                }),
        );
        out
    }

    /// Pending approval gates, then agents waiting on a permission prompt (#162).
    pub fn approval_rows(&self) -> Vec<ApprovalRow> {
        let Some(snap) = self.snapshot.as_ref() else {
            return Vec::new();
        };
        let items = || {
            snap.inbox
                .blocking
                .iter()
                .chain(&snap.inbox.ready_fyi)
                .chain(&snap.inbox.background)
        };
        let text = |item: &InboxItem, key: &str| {
            item.payload
                .get(key)
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(String::from)
        };
        let mut rows: Vec<ApprovalRow> = items()
            .filter(|i| i.kind == "approval.requested" && i.acked_at_ms.is_none())
            .filter_map(|i| {
                let entity_kind = i.entity_kind?;
                let entity_id = i.entity_id.clone()?;
                let label = text(i, "code")
                    .map(|c| format!("#{}", c.trim_start_matches('#')))
                    .unwrap_or_else(|| entity_id.clone());
                Some(ApprovalRow::Gate {
                    item_id: i.id.clone(),
                    entity_kind,
                    entity_id,
                    label,
                    title: text(i, "title").unwrap_or_else(|| "Human sign-off required".into()),
                })
            })
            .collect();
        for a in &snap.agents {
            let Some(tel) = a
                .telemetry
                .as_ref()
                .filter(|t| t.presence_state == PresenceState::AwaitingApproval)
            else {
                continue;
            };
            let alert = items().find(|i| {
                i.kind == "agent.awaiting_approval"
                    && i.acked_at_ms.is_none()
                    && i.payload.get("agent_principal_id").and_then(|v| v.as_str())
                        == Some(a.agent.principal_id.0.as_str())
            });
            rows.push(ApprovalRow::Agent {
                handle: a.agent.handle.clone(),
                summary: tel
                    .approval_summary
                    .clone()
                    .unwrap_or_else(|| "Waiting for a tool permission approval".into()),
                since_ms: tel.approval_since_ms,
                task_id: tel.current_task_id.as_ref().map(|t| t.0.clone()),
                alert_item_id: alert.map(|i| i.id.clone()),
            });
        }
        rows
    }

    /// Whether this TUI's principal is subscribed (not muted, not absent) to the loaded thread,
    /// as the web decides it for its mute toggle (#162). `None` until that thread is loaded.
    pub fn subscribed_to_open_thread(&self) -> Option<bool> {
        let thread = self.selected_thread()?;
        if self.active_thread_id.as_deref() != Some(thread.id.0.as_str()) {
            return None;
        }
        let me = self.snapshot.as_ref()?.me_principal_id.as_deref()?;
        Some(
            self.active_thread_subs
                .iter()
                .any(|sub| sub.principal_id.0 == me && sub.state == SubscriptionState::Subscribed),
        )
    }

    pub fn board_selectable_indices(&self) -> Vec<usize> {
        self.board_rows()
            .into_iter()
            .filter_map(|r| match r {
                BoardRow::TaskRow { task_idx, .. } => Some(task_idx),
                BoardRow::SectionHeader { .. } => None,
            })
            .collect()
    }

    pub fn selected_task(&self) -> Option<&Task> {
        let snap = self.snapshot.as_ref()?;
        let rows = self.board_rows();
        let sel = self.board_state.selected()?;
        match rows.get(sel) {
            Some(BoardRow::TaskRow { task_idx, .. }) => snap.tasks.get(*task_idx),
            _ => {
                // Fallback to first selectable task row.
                rows.iter().find_map(|r| match r {
                    BoardRow::TaskRow { task_idx, .. } => snap.tasks.get(*task_idx),
                    _ => None,
                })
            }
        }
    }

    pub fn open_questions(&self) -> Vec<&Question> {
        let Some(ref snap) = self.snapshot else {
            return Vec::new();
        };
        let mut qs: Vec<&Question> = snap
            .questions
            .iter()
            .filter(|q| self.show_all || q.state == QuestionState::Open)
            .collect();
        qs.sort_by(|a, b| {
            let a_open = a.state == QuestionState::Open;
            let b_open = b.state == QuestionState::Open;
            b_open
                .cmp(&a_open)
                .then_with(|| a.priority.cmp(&b.priority))
                .then_with(|| b.created_at_ms.cmp(&a.created_at_ms))
        });
        qs
    }

    pub fn selected_question(&self) -> Option<&Question> {
        if self.inbox_tier != InboxTierTab::Blocking {
            return None;
        }
        let qs = self.open_questions();
        let idx = self.inbox_state.selected()?;
        qs.get(idx).copied()
    }

    pub fn inbox_items_for_active_tier(&self) -> Vec<&InboxItem> {
        let Some(ref snap) = self.snapshot else {
            return Vec::new();
        };
        fn without_mentions(items: &[InboxItem]) -> Vec<&InboxItem> {
            items.iter().filter(|i| !is_mention_item(i)).collect()
        }
        match self.inbox_tier {
            InboxTierTab::Blocking => without_mentions(&snap.inbox.blocking),
            InboxTierTab::Mentions => {
                let mut out: Vec<&InboxItem> = snap
                    .inbox
                    .blocking
                    .iter()
                    .chain(&snap.inbox.ready_fyi)
                    .chain(&snap.inbox.background)
                    .filter(|i| is_mention_item(i))
                    .collect();
                out.sort_by_key(|i| std::cmp::Reverse(i.created_at_ms));
                out
            }
            InboxTierTab::ReadyFyi => without_mentions(&snap.inbox.ready_fyi),
            InboxTierTab::Background => without_mentions(&snap.inbox.background),
        }
    }

    pub fn visible_decisions(&self) -> Vec<&Decision> {
        let Some(ref snap) = self.snapshot else {
            return Vec::new();
        };
        let mut out: Vec<&Decision> = snap
            .decisions
            .iter()
            .filter(|d| {
                self.show_all
                    || matches!(
                        d.status,
                        DecisionStatus::Accepted | DecisionStatus::Proposed
                    )
            })
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.num));
        out
    }

    pub fn selected_decision(&self) -> Option<&Decision> {
        let list = self.visible_decisions();
        let idx = self.decision_state.selected()?;
        list.get(idx).copied()
    }

    pub fn visible_artifacts(&self) -> Vec<&TuiArtifactWire> {
        let Some(ref snap) = self.snapshot else {
            return Vec::new();
        };
        let mut out: Vec<&TuiArtifactWire> = snap
            .artifacts
            .iter()
            .filter(|a| {
                self.artifact_kind_filter.matches(a.artifact.kind)
                    && (self.show_all
                        || !matches!(
                            a.artifact.status,
                            ArtifactStatus::Superseded | ArtifactStatus::Archived
                        ))
            })
            .collect();
        out.sort_by_key(|a| std::cmp::Reverse(a.artifact.num));
        out
    }

    pub fn selected_artifact(&self) -> Option<&TuiArtifactWire> {
        let list = self.visible_artifacts();
        let idx = self.artifact_state.selected()?;
        list.get(idx).copied()
    }

    pub fn in_review_artifact_count(&self) -> usize {
        self.snapshot
            .as_ref()
            .map(|s| {
                s.artifacts
                    .iter()
                    .filter(|a| a.artifact.status == ArtifactStatus::InReview)
                    .count()
            })
            .unwrap_or(0)
    }

    pub fn artifacts_for_task<'a>(&'a self, task_id: &str) -> Vec<&'a TuiArtifactWire> {
        let Some(ref snap) = self.snapshot else {
            return Vec::new();
        };
        snap.artifacts
            .iter()
            .filter(|a| {
                a.artifact.entity_kind == Some(EntityKind::Task)
                    && a.artifact.entity_id.as_deref() == Some(task_id)
            })
            .collect()
    }

    /// Room entries including the virtual "Tasks & Items" bucket at the end.
    pub fn room_entries(&self) -> Vec<(String, String, bool)> {
        let mut out: Vec<(String, String, bool)> = self
            .snapshot
            .as_ref()
            .map(|s| {
                s.rooms
                    .iter()
                    .map(|r| (r.id.0.clone(), format!("#{}", r.slug), r.coordinator_watch))
                    .collect()
            })
            .unwrap_or_default();
        out.push((
            ENTITY_THREADS_VIRTUAL_ID.to_string(),
            "Tasks & Items".to_string(),
            false,
        ));
        out
    }

    pub fn active_room_id(&self) -> Option<String> {
        let entries = self.room_entries();
        entries
            .get(self.room_idx.min(entries.len().saturating_sub(1)))
            .map(|(id, _, _)| id.clone())
    }

    pub fn visible_threads(&self) -> Vec<&Thread> {
        let Some(ref snap) = self.snapshot else {
            return Vec::new();
        };
        let Some(rid) = self.active_room_id() else {
            return Vec::new();
        };
        let mut out: Vec<&Thread> = if rid == ENTITY_THREADS_VIRTUAL_ID {
            snap.threads
                .iter()
                .filter(|t| t.room_id.is_none())
                .collect()
        } else {
            snap.threads
                .iter()
                .filter(|t| t.room_id.as_ref().is_some_and(|r| r.0 == rid))
                .collect()
        };
        out.sort_by(|a, b| {
            b.last_message_at_ms
                .unwrap_or(b.created_at_ms)
                .cmp(&a.last_message_at_ms.unwrap_or(a.created_at_ms))
        });
        out
    }

    pub fn selected_thread(&self) -> Option<&Thread> {
        let list = self.visible_threads();
        let idx = self.thread_state.selected()?;
        list.get(idx).copied()
    }

    /// The thread/entity targeted by the docked inline reply bar in the current view (#149).
    pub fn active_inline_reply_target(&self) -> Option<InlineReplyTarget> {
        match self.active_view {
            ActiveView::Rooms => self.selected_thread().map(|th| {
                let label = if th.title.trim().is_empty() {
                    "Thread".to_string()
                } else {
                    th.title.clone()
                };
                InlineReplyTarget::Thread {
                    thread_id: th.id.0.clone(),
                    label,
                }
            }),
            ActiveView::Board => self.selected_task().map(|t| InlineReplyTarget::Entity {
                entity_kind: EntityKind::Task,
                entity_id: t.id.0.clone(),
                label: format!("Task #{}", t.code),
            }),
            ActiveView::Inbox if self.inbox_tier == InboxTierTab::Blocking => {
                self.selected_question().map(|q| InlineReplyTarget::Entity {
                    entity_kind: EntityKind::Question,
                    entity_id: q.id.0.clone(),
                    label: format!("Q{}", q.num),
                })
            }
            ActiveView::Inbox if self.inbox_tier != InboxTierTab::Background => {
                let idx = self.inbox_state.selected()?;
                let item = self.inbox_items_for_active_tier().get(idx).copied()?;
                let thread_id = item.thread_id.as_ref()?.0.clone();
                let label = item
                    .payload
                    .get("thread_title")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("Thread")
                    .to_string();
                Some(InlineReplyTarget::Thread { thread_id, label })
            }
            ActiveView::Decisions => self.selected_decision().map(|d| InlineReplyTarget::Entity {
                entity_kind: EntityKind::Decision,
                entity_id: d.id.0.clone(),
                label: format!("D{}", d.num),
            }),
            ActiveView::Artifacts => self.selected_artifact().map(|a| InlineReplyTarget::Entity {
                entity_kind: EntityKind::Artifact,
                entity_id: a.artifact.id.0.clone(),
                label: a.code(),
            }),
            _ => None,
        }
    }

    /// Optimistically clear unacked `thread.reply` and `message.mention` inbox items for
    /// `thread_id` so unread badges vanish immediately; returns their IDs for server acking (#149).
    pub fn clear_unread_for_thread_locally(&mut self, thread_id: &str) -> Vec<String> {
        let prev_inbox = self.selected_ids(&[SelectableList::Inbox]);
        let Some(snap) = self.snapshot.as_mut() else {
            return Vec::new();
        };
        let is_match = |item: &InboxItem| {
            item.acked_at_ms.is_none()
                && item.thread_id.as_ref().is_some_and(|t| t.0 == thread_id)
                && matches!(item.kind.as_str(), "thread.reply" | "message.mention")
        };
        let mut ids = Vec::new();
        for list in [
            &mut snap.inbox.blocking,
            &mut snap.inbox.ready_fyi,
            &mut snap.inbox.background,
        ] {
            list.retain(|item| {
                if is_match(item) {
                    ids.push(item.id.clone());
                    false
                } else {
                    true
                }
            });
        }
        if ids.is_empty() {
            return ids;
        }
        snap.inbox.counts.blocking = snap.inbox.blocking.len();
        snap.inbox.counts.ready_fyi = snap.inbox.ready_fyi.len();
        snap.inbox.counts.background = snap.inbox.background.len();
        snap.inbox.counts.total =
            snap.inbox.counts.blocking + snap.inbox.counts.ready_fyi + snap.inbox.counts.background;
        // Items removed above the selected one must not move the Inbox selection (#172).
        self.reselect_by_id(&prev_inbox);
        self.clamp_all_selections();
        ids
    }

    pub fn clamp_all_selections(&mut self) {
        // Board selection: snap to first TaskRow if pointing at a section header or OOB.
        let rows = self.board_rows();
        let cur = self.board_state.selected();
        let valid = cur.and_then(|i| match rows.get(i) {
            Some(BoardRow::TaskRow { .. }) => Some(i),
            _ => None,
        });
        let next_board = valid.or_else(|| {
            rows.iter()
                .position(|r| matches!(r, BoardRow::TaskRow { .. }))
        });
        self.board_state.select(next_board);

        let inbox_len = match self.inbox_tier {
            InboxTierTab::Blocking => self.open_questions().len(),
            _ => self.inbox_items_for_active_tier().len(),
        };
        clamp_list_state(&mut self.inbox_state, inbox_len);

        let room_len = self.room_entries().len();
        if room_len == 0 {
            self.room_idx = 0;
        } else if self.room_idx >= room_len {
            self.room_idx = room_len - 1;
        }
        let thread_len = self.visible_threads().len();
        clamp_list_state(&mut self.thread_state, thread_len);

        let dec_len = self.visible_decisions().len();
        clamp_list_state(&mut self.decision_state, dec_len);

        let art_len = self.visible_artifacts().len();
        clamp_list_state(&mut self.artifact_state, art_len);

        let ev_len = self.snapshot.as_ref().map(|s| s.events.len()).unwrap_or(0);
        clamp_list_state(&mut self.timeline_state, ev_len);

        let party_len = self.snapshot.as_ref().map(|s| s.agents.len()).unwrap_or(0);
        clamp_list_state(&mut self.party_state, party_len);
    }

    /// Build immediate client-side Quick Jump results (Projects + Views + cached Tasks/Questions/Decisions/Threads)
    /// merged with any server-side FTS5 search hits.
    pub fn rebuild_quick_jump_results(&mut self) {
        let query = match &self.overlay {
            OverlayState::QuickJump { query, .. } => query.as_str().trim().to_ascii_lowercase(),
            _ => return,
        };
        let mut results: Vec<QuickJumpEntry> = Vec::new();
        let matches = |text: &str| query.is_empty() || text.to_ascii_lowercase().contains(&query);

        for v in ActiveView::ALL {
            if matches(v.label()) {
                results.push(QuickJumpEntry {
                    kind: "view".into(),
                    label: format!("View: {}", v.label()),
                    detail: format!("Key {}", v.key_num()),
                    target: JumpTarget::View(v),
                });
            }
        }
        for p in &self.projects {
            if matches(&p.project.name) || matches(&p.project.slug) {
                results.push(QuickJumpEntry {
                    kind: "project".into(),
                    label: p.project.name.clone(),
                    detail: format!(
                        "{} ({}/{} · {}Q)",
                        p.project.slug, p.done_tasks, p.total_tasks, p.open_questions
                    ),
                    target: JumpTarget::Project(p.project.id.0.clone()),
                });
            }
        }
        if let Some(ref snap) = self.snapshot {
            for t in &snap.tasks {
                if t.deleted_at_ms.is_some() {
                    continue;
                }
                if matches(&t.code) || matches(&t.title) {
                    results.push(QuickJumpEntry {
                        kind: "task".into(),
                        label: format!("#{} {}", t.code, t.title),
                        detail: format!("P{} · {}", t.priority, t.status.as_str()),
                        target: JumpTarget::Task(t.id.0.clone()),
                    });
                }
            }
            for q in &snap.questions {
                let code = format!("Q{}", q.num);
                if matches(&code) || matches(&q.title) {
                    results.push(QuickJumpEntry {
                        kind: "question".into(),
                        label: format!("{code} {}", q.title),
                        detail: q.state.as_str().to_string(),
                        target: JumpTarget::Question(q.id.0.clone()),
                    });
                }
            }
            for d in &snap.decisions {
                let code = format!("D{}", d.num);
                if matches(&code) || matches(&d.title) {
                    results.push(QuickJumpEntry {
                        kind: "decision".into(),
                        label: format!("{code} {}", d.title),
                        detail: d.status.as_str().to_string(),
                        target: JumpTarget::Decision(d.id.0.clone()),
                    });
                }
            }
            for a in &snap.artifacts {
                let code = a.code();
                if matches(&code) || matches(&a.artifact.title) || matches(a.artifact.kind.as_str())
                {
                    results.push(QuickJumpEntry {
                        kind: "artifact".into(),
                        label: format!("{code} {}", a.artifact.title),
                        detail: format!(
                            "{} · {}",
                            a.artifact.kind.as_str(),
                            a.artifact.status.as_str()
                        ),
                        target: JumpTarget::Artifact(a.artifact.id.0.clone()),
                    });
                }
            }
        }
        // Merge FTS5 server hits (avoiding duplicates by target).
        for hit in &self.last_search_hits {
            let target = match hit.entity_kind.as_str() {
                "task" => JumpTarget::Task(hit.entity_id.clone()),
                "question" => JumpTarget::Question(hit.entity_id.clone()),
                "decision" => JumpTarget::Decision(hit.entity_id.clone()),
                "artifact" => JumpTarget::Artifact(hit.entity_id.clone()),
                "message" => {
                    if hit.code.starts_with("thr_") {
                        JumpTarget::Thread(hit.code.clone())
                    } else {
                        continue;
                    }
                }
                _ => continue,
            };
            if !results.iter().any(|r| r.target == target) {
                results.push(QuickJumpEntry {
                    kind: hit.entity_kind.as_str().to_string(),
                    label: hit.title.clone(),
                    detail: hit.snippet.clone(),
                    target,
                });
            }
        }

        if let OverlayState::QuickJump {
            results: ref mut dst,
            ref mut selected,
            ..
        } = self.overlay
        {
            *dst = results;
            if dst.is_empty() {
                *selected = 0;
            } else if *selected >= dst.len() {
                *selected = dst.len() - 1;
            }
        }
    }
}

/// Room slug derived from a typed name, exactly as the server normalises it (#164).
pub fn room_slug(name: &str) -> String {
    if name.chars().any(|c| c.is_ascii_alphanumeric()) {
        estado_core::project::slugify(name)
    } else {
        "room".to_string()
    }
}

/// A chat `@mention` is its own inbox category, never a tier item (#147).
pub fn is_mention_item(item: &InboxItem) -> bool {
    item.kind == "message.mention"
}

pub fn clamp_list_state(state: &mut ListState, len: usize) {
    if len == 0 {
        state.select(None);
    } else {
        let cur = state.selected().unwrap_or(0);
        state.select(Some(cur.min(len - 1)));
    }
}

// ---------------------------------------------------------------------------
// Formatting Helpers (reused by views.rs, overlays.rs, and unit tests)
// ---------------------------------------------------------------------------

pub fn format_relative_time(now_ms: i64, ts_ms: i64) -> String {
    let diff_secs = ((now_ms - ts_ms).max(0)) / 1_000;
    if diff_secs < 5 {
        "now".to_string()
    } else if diff_secs < 60 {
        format!("{diff_secs}s")
    } else if diff_secs < 3_600 {
        format!("{}m", diff_secs / 60)
    } else if diff_secs < 86_400 {
        format!("{}h", diff_secs / 3_600)
    } else {
        format!("{}d", diff_secs / 86_400)
    }
}

pub fn format_duration_ms(ms: i64) -> String {
    let secs = (ms.max(0)) / 1_000;
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m", secs / 60)
    } else {
        let h = secs / 3_600;
        let m = (secs % 3_600) / 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h{m}m")
        }
    }
}

pub fn format_event_summary(ev: &EventEnvelope) -> String {
    let p = &ev.payload;
    let code = p.get("code").and_then(|v| v.as_str());
    let title = p.get("title").and_then(|v| v.as_str());
    let msg = p
        .get("msg")
        .or_else(|| p.get("note"))
        .or_else(|| p.get("reason"))
        .or_else(|| p.get("summary"))
        .or_else(|| p.get("body"))
        .and_then(|v| v.as_str());
    let pct = p.get("pct").and_then(|v| v.as_u64());
    let num = p.get("num").and_then(|v| v.as_u64());

    let mut parts: Vec<String> = Vec::new();
    if let Some(c) = code {
        parts.push(c.to_string());
    } else if let Some(n) = num {
        let prefix = match ev.entity_kind.as_deref() {
            Some("question") => "Q",
            Some("decision") => "D",
            Some("epic") => "E",
            Some("milestone") => "MS",
            _ => "#",
        };
        parts.push(format!("{prefix}{n}"));
    }
    if let Some(pct_v) = pct {
        parts.push(format!("{pct_v}%"));
    }
    if let Some(t) = title {
        parts.push(collapse_whitespace(t));
    }
    if let Some(m) = msg
        && title != Some(m)
    {
        parts.push(collapse_whitespace(m));
    }
    if parts.is_empty() {
        ev.entity_id.clone().unwrap_or_else(|| ev.kind.clone())
    } else {
        parts.join(" ")
    }
}

pub fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_tier_collects_mentions_from_every_tier_and_excludes_them_elsewhere() {
        let mut app = crate::tui::views::test_support::app();
        // Fixture: blocking has a (pre-#145) mention; add a ready_fyi mention as well.
        let mut fresh = app.snapshot.as_ref().unwrap().inbox.blocking[0].clone();
        fresh.id = "ibx_fresh".into();
        fresh.tier = estado_core::identity::InboxTier::ReadyFyi;
        fresh.created_at_ms += 10_000;
        app.snapshot.as_mut().unwrap().inbox.ready_fyi.push(fresh);

        let ids = |app: &TuiApp| -> Vec<String> {
            app.inbox_items_for_active_tier()
                .iter()
                .map(|i| i.id.clone())
                .collect()
        };
        app.inbox_tier = InboxTierTab::Mentions;
        assert_eq!(
            ids(&app),
            vec!["ibx_fresh", "ibx_1"],
            "newest first, from all tiers"
        );
        app.inbox_tier = InboxTierTab::ReadyFyi;
        assert_eq!(
            ids(&app),
            vec!["ibx_2"],
            "mentions excluded from Ready & FYI"
        );
        app.inbox_tier = InboxTierTab::Background;
        assert_eq!(ids(&app), vec!["ibx_3"]);

        assert_eq!(InboxTierTab::Blocking.next(), InboxTierTab::Mentions);
        assert_eq!(InboxTierTab::Mentions.next(), InboxTierTab::ReadyFyi);
        assert_eq!(InboxTierTab::Background.next(), InboxTierTab::Blocking);
        assert_eq!(InboxTierTab::Mentions.label(), "Mentions");
    }

    #[test]
    fn active_view_cycles_all_seven_views() {
        let mut v = ActiveView::Overview;
        for expected in ActiveView::ALL {
            assert_eq!(v, expected);
            v = v.next();
        }
        assert_eq!(v, ActiveView::Overview);
        assert_eq!(ActiveView::Overview.prev(), ActiveView::Artifacts);
        assert_eq!(ActiveView::from_key_num('4'), Some(ActiveView::Rooms));
        assert_eq!(ActiveView::from_key_num('8'), Some(ActiveView::Artifacts));
    }

    #[test]
    fn event_summary_and_relative_time_formatting() {
        let ev1 = EventEnvelope {
            id: "evt_1".into(),
            project_id: estado_core::ids::ProjectId("prj_1".into()),
            seq: 1,
            kind: "task.progress".into(),
            entity_kind: Some("task".into()),
            entity_id: Some("tsk_1".into()),
            actor_principal_id: estado_core::ids::PrincipalId("prn_1".into()),
            owner_principal_id: None,
            credential_id: None,
            origin_connector_id: None,
            payload: serde_json::json!({ "code": "119", "pct": 75, "msg": "Added\nnewline   support" }),
            created_at_ms: 100_000,
        };
        assert_eq!(format_event_summary(&ev1), "119 75% Added newline support");

        let ev2 = EventEnvelope {
            id: "evt_2".into(),
            project_id: estado_core::ids::ProjectId("prj_1".into()),
            seq: 2,
            kind: "question.asked".into(),
            entity_kind: Some("question".into()),
            entity_id: Some("q_1".into()),
            actor_principal_id: estado_core::ids::PrincipalId("prn_1".into()),
            owner_principal_id: None,
            credential_id: None,
            origin_connector_id: None,
            payload: serde_json::json!({ "num": 7, "title": "Use SSE?" }),
            created_at_ms: 100_000,
        };
        assert_eq!(format_event_summary(&ev2), "Q7 Use SSE?");

        assert_eq!(format_relative_time(100_000, 98_000), "now");
        assert_eq!(format_relative_time(100_000, 70_000), "30s");
        assert_eq!(format_relative_time(400_000, 100_000), "5m");
        assert_eq!(format_relative_time(7_300_000, 100_000), "2h");
        assert_eq!(format_relative_time(200_000_000, 1_000_000), "2d");
    }
}

/// #172: a snapshot that lists a new item above the selected one must not move the selection,
/// nor what `c` / `y` / `a` act on, to a different item; re-selecting the same item is no change.
#[cfg(test)]
mod selection_by_id_tests {
    use super::*;
    use crate::tui::actions::TuiAction;
    use crate::tui::engine::{EngineCmd, EngineEvent};
    use crate::tui::views::test_support::{AGENT_B, NOW, app, question, task};
    use crate::tui::{apply_engine_event, handle_key};
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use estado_core::identity::InboxTier;
    use estado_core::ids::{DecisionId, EventId, PrincipalId, ProjectId, RoomId, ThreadId};
    use std::sync::mpsc::{self, Receiver, Sender};

    fn press(app: &mut TuiApp, code: KeyCode, tx: &Sender<EngineCmd>) {
        handle_key(app, KeyEvent::new(code, KeyModifiers::NONE), tx);
    }

    fn drain(rx: &Receiver<EngineCmd>) -> Vec<EngineCmd> {
        rx.try_iter().collect()
    }

    /// Deliver the current snapshot with `edit` applied, as the engine would after a change.
    fn refresh(app: &mut TuiApp, tx: &Sender<EngineCmd>, edit: impl FnOnce(&mut TuiSnapshot)) {
        let mut snap = app.snapshot.clone().expect("snapshot");
        edit(&mut snap);
        apply_engine_event(app, EngineEvent::Snapshot(Box::new(snap)), tx);
    }

    /// Ids of the task / entity chat / thread detail loads among `cmds`.
    fn detail_loads(cmds: &[EngineCmd]) -> Vec<String> {
        cmds.iter()
            .filter_map(|c| match c {
                EngineCmd::LoadTaskDetails { task_id } => Some(task_id.clone()),
                EngineCmd::LoadEntityChat { entity_id, .. } => Some(entity_id.clone()),
                EngineCmd::LoadThread { thread_id } => Some(thread_id.clone()),
                _ => None,
            })
            .collect()
    }

    /// Entity or thread id the docked reply box (`c`) would post to.
    fn reply_target_id(app: &TuiApp) -> Option<String> {
        match app.active_inline_reply_target()? {
            InlineReplyTarget::Entity { entity_id, .. } => Some(entity_id),
            InlineReplyTarget::Thread { thread_id, .. } => Some(thread_id),
        }
    }

    /// `c` focuses the reply box; returns its target and unfocuses it again.
    fn c_target(app: &mut TuiApp, tx: &Sender<EngineCmd>) -> Option<String> {
        press(app, KeyCode::Char('c'), tx);
        assert!(app.inline_composer.focused, "c focuses the reply box");
        let target = reply_target_id(app);
        press(app, KeyCode::Esc, tx);
        target
    }

    fn board_row_of(app: &TuiApp, task_id: &str) -> usize {
        let snap = app.snapshot.as_ref().expect("snapshot");
        app.board_rows()
            .iter()
            .position(|r| {
                matches!(r, BoardRow::TaskRow { task_idx, .. } if snap.tasks[*task_idx].id.0 == task_id)
            })
            .expect("task row")
    }

    #[test]
    fn new_question_above_keeps_the_selected_question_and_its_c_y_a_targets() {
        let (tx, rx) = mpsc::channel();
        let mut app = app();
        press(&mut app, KeyCode::Char('3'), &tx);
        let selected = |app: &TuiApp| app.selected_question().map(|q| q.id.0.clone());
        assert_eq!(selected(&app).as_deref(), Some("qst_71"));
        apply_engine_event(
            &mut app,
            EngineEvent::EntityChatLoaded {
                entity_key: "question:qst_71".into(),
                thread_id: "thr_q71".into(),
                messages: Vec::new(),
            },
            &tx,
        );
        app.inspector_scroll = 7;
        drain(&rx);

        // A newer open P0 question sorts above Q71.
        refresh(&mut app, &tx, |s| {
            let mut q = question(72, QuestionState::Open, 0, "Newer blocker");
            q.created_at_ms = NOW - 1_000;
            s.questions.push(q);
        });
        assert_eq!(app.open_questions()[0].num, 72, "fixture: Q72 listed first");
        assert_eq!(selected(&app).as_deref(), Some("qst_71"));
        assert!(
            detail_loads(&drain(&rx)).is_empty(),
            "same question: nothing to reload"
        );
        assert_eq!(app.inspector_scroll, 7, "same question: scroll kept");

        assert_eq!(c_target(&mut app, &tx).as_deref(), Some("qst_71"));
        press(&mut app, KeyCode::Char('a'), &tx);
        assert!(
            matches!(
                &app.overlay,
                OverlayState::Composer { kind: ComposerKind::AnswerQuestion { question_id, .. }, .. }
                    if question_id == "qst_71"
            ),
            "a answers Q71"
        );
        app.overlay = OverlayState::None;
        press(&mut app, KeyCode::Char('y'), &tx);
        assert!(
            matches!(
                &app.overlay,
                OverlayState::ConfirmAcceptPick { question_id, .. } if question_id == "qst_71"
            ),
            "y accepts Q71's pick"
        );
    }

    #[test]
    fn new_inbox_item_above_keeps_the_selected_item_and_its_c_y_targets() {
        for tier in [
            InboxTierTab::Mentions,
            InboxTierTab::ReadyFyi,
            InboxTierTab::Background,
        ] {
            let (tx, rx) = mpsc::channel();
            let mut app = app();
            press(&mut app, KeyCode::Char('3'), &tx);
            app.inbox_tier = tier;
            app.clamp_all_selections();
            let original = (*app.inbox_items_for_active_tier()[0]).clone();
            app.inspector_scroll = 7;

            refresh(&mut app, &tx, |s| {
                let mut newer = original.clone();
                newer.id = "ibx_new".into();
                newer.thread_id = Some(ThreadId("thr_other".into()));
                newer.created_at_ms += 10_000;
                let list = match original.tier {
                    InboxTier::Blocking => &mut s.inbox.blocking,
                    InboxTier::ReadyFyi => &mut s.inbox.ready_fyi,
                    InboxTier::Background => &mut s.inbox.background,
                };
                list.insert(0, newer);
            });
            let ids: Vec<&str> = app
                .inbox_items_for_active_tier()
                .iter()
                .map(|i| i.id.as_str())
                .collect();
            assert_eq!(ids, vec!["ibx_new", original.id.as_str()], "{tier:?}");
            assert_eq!(
                app.selected_item_key(),
                Some(format!("Needs You:{}", original.id)),
                "{tier:?}"
            );
            assert_eq!(app.inspector_scroll, 7, "{tier:?}: same item, scroll kept");

            if tier != InboxTierTab::Background {
                assert_eq!(
                    c_target(&mut app, &tx).as_deref(),
                    Some("thr_planning"),
                    "{tier:?}: c replies in the selected item's thread"
                );
            }
            drain(&rx);
            press(&mut app, KeyCode::Char('y'), &tx);
            let acked: Vec<String> = drain(&rx)
                .into_iter()
                .filter_map(|c| match c {
                    EngineCmd::ExecuteAction(TuiAction::AckInboxItem { item_id }) => Some(item_id),
                    _ => None,
                })
                .collect();
            assert_eq!(acked, vec![original.id.clone()], "{tier:?}: y acks it");
        }
    }

    #[test]
    fn new_task_above_keeps_the_selected_task_without_reloading_it() {
        let (tx, rx) = mpsc::channel();
        let mut app = app();
        assert_eq!(app.active_view, ActiveView::Board);
        let row = board_row_of(&app, "tsk_140");
        app.board_state.select(Some(row));
        apply_engine_event(
            &mut app,
            EngineEvent::TaskCapsule {
                task_id: "tsk_140".into(),
                capsule: None,
            },
            &tx,
        );
        app.inspector_scroll = 7;
        drain(&rx);

        // A P0 task jumps to the top of IN PROGRESS.
        refresh(&mut app, &tx, |s| {
            s.tasks
                .push(task(141, None, TaskStatus::InProgress, 0, "Hotfix"));
        });
        assert!(board_row_of(&app, "tsk_141") < board_row_of(&app, "tsk_140"));
        assert_eq!(
            app.selected_task().map(|t| t.id.0.as_str()),
            Some("tsk_140")
        );
        assert!(detail_loads(&drain(&rx)).is_empty(), "same task: no reload");
        assert_eq!(app.inspector_scroll, 7, "same task: scroll kept");
        assert_eq!(c_target(&mut app, &tx).as_deref(), Some("tsk_140"));
    }

    #[test]
    fn toggling_show_all_keeps_the_selected_task() {
        let (tx, rx) = mpsc::channel();
        let mut app = app();
        // Hidden done subtasks of the first board task: show-all reveals them above tsk_140.
        let first = {
            let snap = app.snapshot.as_ref().expect("snapshot");
            app.board_rows()
                .iter()
                .find_map(|r| match r {
                    BoardRow::TaskRow { task_idx, .. } => Some(snap.tasks[*task_idx].task_num),
                    _ => None,
                })
                .expect("a task row")
        };
        refresh(&mut app, &tx, |s| {
            for n in 1..=5 {
                s.tasks.push(task(
                    first,
                    Some(90 + n),
                    TaskStatus::Done,
                    0,
                    "Old subtask",
                ));
            }
        });
        let row = board_row_of(&app, "tsk_140");
        app.board_state.select(Some(row));
        drain(&rx);

        press(&mut app, KeyCode::Char('A'), &tx);
        assert!(app.show_all);
        assert_ne!(
            board_row_of(&app, "tsk_140"),
            row,
            "show-all should move the row, or this test proves nothing"
        );
        assert_eq!(
            app.selected_task().map(|t| t.id.0.as_str()),
            Some("tsk_140")
        );

        press(&mut app, KeyCode::Char('A'), &tx);
        assert_eq!(
            app.selected_task().map(|t| t.id.0.as_str()),
            Some("tsk_140")
        );
    }

    #[test]
    fn new_decision_above_keeps_the_selected_decision() {
        let (tx, rx) = mpsc::channel();
        let mut app = app();
        press(&mut app, KeyCode::Char('5'), &tx);
        let selected = |app: &TuiApp| app.selected_decision().map(|d| d.id.0.clone());
        assert_eq!(selected(&app).as_deref(), Some("dec_44"));
        apply_engine_event(
            &mut app,
            EngineEvent::EntityChatLoaded {
                entity_key: "decision:dec_44".into(),
                thread_id: "thr_d44".into(),
                messages: Vec::new(),
            },
            &tx,
        );
        app.inspector_scroll = 7;
        drain(&rx);

        refresh(&mut app, &tx, |s| {
            let mut d = s.decisions[0].clone();
            d.id = DecisionId("dec_45".into());
            d.num = 45;
            d.status = DecisionStatus::Proposed;
            s.decisions.push(d);
        });
        assert_eq!(
            app.visible_decisions()[0].num,
            45,
            "fixture: D45 listed first"
        );
        assert_eq!(selected(&app).as_deref(), Some("dec_44"));
        assert!(
            detail_loads(&drain(&rx)).is_empty(),
            "same decision: no reload"
        );
        assert_eq!(app.inspector_scroll, 7);
        assert_eq!(c_target(&mut app, &tx).as_deref(), Some("dec_44"));
    }

    #[test]
    fn new_event_above_keeps_the_selected_timeline_event() {
        let (tx, _rx) = mpsc::channel();
        let mut app = app();
        press(&mut app, KeyCode::Char('6'), &tx);
        press(&mut app, KeyCode::Char('j'), &tx);
        assert_eq!(app.selected_item_key().as_deref(), Some("Timeline:evt_1"));

        refresh(&mut app, &tx, |s| {
            let mut ev = s.events[0].clone();
            ev.id = EventId("evt_3".into());
            ev.seq = 3;
            s.events.insert(0, ev);
        });
        assert_eq!(app.selected_item_key().as_deref(), Some("Timeline:evt_1"));
    }

    #[test]
    fn new_agent_above_keeps_the_selected_party_member() {
        let (tx, _rx) = mpsc::channel();
        let mut app = app();
        press(&mut app, KeyCode::Char('7'), &tx);
        press(&mut app, KeyCode::Char('j'), &tx);
        let key = format!("Party:{AGENT_B}");
        assert_eq!(app.selected_item_key(), Some(key.clone()));

        refresh(&mut app, &tx, |s| {
            let mut a = s.agents[0].clone();
            a.agent.principal_id = PrincipalId("prn_new".into());
            a.agent.handle = "maya/new-owl".into();
            s.agents.insert(0, a);
        });
        assert_eq!(app.selected_item_key(), Some(key));
    }

    /// Folded into the same helper as the other lists; #168 already kept these by id.
    #[test]
    fn new_room_above_keeps_the_open_room_and_thread() {
        let (tx, rx) = mpsc::channel();
        let mut app = app();
        press(&mut app, KeyCode::Char('4'), &tx);
        press(&mut app, KeyCode::Left, &tx);
        press(&mut app, KeyCode::Down, &tx);
        assert_eq!(
            app.active_room_id().as_deref(),
            Some(ENTITY_THREADS_VIRTUAL_ID)
        );
        let thread = |app: &TuiApp| app.selected_thread().map(|t| t.id.0.clone());
        assert_eq!(thread(&app).as_deref(), Some("thr_task138"));
        apply_engine_event(
            &mut app,
            EngineEvent::ThreadLoaded {
                thread_id: "thr_task138".into(),
                messages: Vec::new(),
                subscriptions: Vec::new(),
            },
            &tx,
        );
        drain(&rx);

        refresh(&mut app, &tx, |s| {
            let mut room = s.rooms[0].clone();
            room.id = RoomId("rm_new".into());
            room.slug = "new".into();
            s.rooms.insert(0, room);
        });
        assert_eq!(
            app.active_room_id().as_deref(),
            Some(ENTITY_THREADS_VIRTUAL_ID)
        );
        assert_eq!(thread(&app).as_deref(), Some("thr_task138"));
        assert!(
            detail_loads(&drain(&rx)).is_empty(),
            "same thread: no reload"
        );
    }

    #[test]
    fn refresh_keeps_the_sidebar_cursor_and_a_project_switch_moves_it() {
        let (tx, _rx) = mpsc::channel();
        let mut app = app();
        let cursor = |app: &TuiApp| app.projects[app.sidebar_project_idx].project.id.0.clone();
        press(&mut app, KeyCode::Char('['), &tx);
        assert_eq!(app.focus, FocusZone::SidebarProjects);
        press(&mut app, KeyCode::Char('j'), &tx);
        assert_eq!(cursor(&app), "prj_voxel");

        // A live refresh of the active project must not yank the cursor back to it.
        refresh(&mut app, &tx, |_| {});
        assert_eq!(
            cursor(&app),
            "prj_voxel",
            "Enter would open the wrong project"
        );

        // Once another project's snapshot arrives, the cursor follows the active project.
        press(&mut app, KeyCode::Char('k'), &tx);
        assert_eq!(cursor(&app), "prj_estado");
        refresh(&mut app, &tx, |s| {
            s.project.id = ProjectId("prj_voxel".into())
        });
        assert_eq!(cursor(&app), "prj_voxel");
    }

    #[test]
    fn clearing_unread_above_keeps_the_selected_inbox_item() {
        let (tx, _rx) = mpsc::channel();
        let mut app = app();
        press(&mut app, KeyCode::Char('3'), &tx);
        app.inbox_tier = InboxTierTab::Mentions;
        refresh(&mut app, &tx, |s| {
            let mut newer = s.inbox.blocking[0].clone();
            newer.id = "ibx_new".into();
            newer.thread_id = Some(ThreadId("thr_other".into()));
            newer.created_at_ms += 10_000;
            s.inbox.ready_fyi.push(newer);
        });
        press(&mut app, KeyCode::Char('j'), &tx);
        assert_eq!(app.selected_item_key().as_deref(), Some("Needs You:ibx_1"));

        // Reading thr_other elsewhere clears its mention, which was listed above.
        assert_eq!(
            app.clear_unread_for_thread_locally("thr_other"),
            vec!["ibx_new"]
        );
        assert_eq!(app.selected_item_key().as_deref(), Some("Needs You:ibx_1"));
    }
}
