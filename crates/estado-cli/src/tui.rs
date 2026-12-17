//! Interactive read-only Terminal TUI viewer (`estado tui`).
//!
//! Strictly HTTP-only: reuses `ResolvedProject`, `ActiveAuth`, and `crate::api_request`
//! (backed by `V2Client`), so it works identically against local loopback servers and
//! remote HTTPS/pinned-TLS servers without ever opening SQLite.

use crate::api_request;
use crate::session::{ActiveAuth, CliError, CliResult, ResolvedProject};
use crossterm::cursor::Show;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use estado_core::clock;
use estado_core::domain::{
    Decision, DecisionStatus, EventEnvelope, Project, Question, QuestionState, Task, TaskStatus,
};
use estado_core::identity::{AgentTelemetry, PresenceState, ProjectAgent};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::{Frame, Terminal};
use serde::Deserialize;
use std::collections::HashMap;
use std::io::{self, IsTerminal};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

const UI_TICK_MS: u64 = 100;
const EVENTS_LIMIT: usize = 30;

// ---------------------------------------------------------------------------
// Wire Types (HTTP JSON)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Deserialize)]
struct TuiOverviewWire {
    project: Project,
    #[serde(default)]
    tasks: Vec<Task>,
}

/// Wire representation of `GET /v1/projects/{id}/agents` entries.
#[derive(Clone, Debug, Deserialize)]
pub struct AgentRosterWire {
    #[serde(flatten)]
    pub agent: ProjectAgent,
    #[serde(default)]
    pub telemetry: Option<AgentTelemetry>,
}

/// Complete point-in-time snapshot fetched over HTTP.
#[derive(Clone, Debug)]
pub struct TuiSnapshot {
    pub project: Project,
    pub tasks: Vec<Task>,
    pub questions: Vec<Question>,
    pub decisions: Vec<Decision>,
    pub agents: Vec<AgentRosterWire>,
    pub events: Vec<EventEnvelope>,
    pub fetched_at_ms: i64,
}

impl TuiSnapshot {
    fn principal_handles(&self) -> HashMap<&str, &str> {
        let mut map = HashMap::with_capacity(self.agents.len());
        for entry in &self.agents {
            map.insert(
                entry.agent.principal_id.0.as_str(),
                entry.agent.handle.as_str(),
            );
        }
        map
    }

    fn resolve_handle(&self, principal_id: &str) -> String {
        let handles = self.principal_handles();
        if let Some(h) = handles.get(principal_id) {
            return format!("@{h}");
        }
        short_principal_id(principal_id)
    }
}

fn short_principal_id(id: &str) -> String {
    let trimmed = id.strip_prefix("prn_").unwrap_or(id);
    if trimmed.len() <= 10 {
        trimmed.to_string()
    } else {
        format!("{}…", &trimmed[..8])
    }
}

// ---------------------------------------------------------------------------
// Background Refresher Messages
// ---------------------------------------------------------------------------

enum RefreshCmd {
    RefreshNow,
    Stop,
}

enum FetchResult {
    Snapshot(Box<TuiSnapshot>),
    Error(String),
}

fn fetch_snapshot(resolved: &ResolvedProject, auth: &ActiveAuth) -> CliResult<TuiSnapshot> {
    let pid = &resolved.project_id;
    let sp = auth.session_path.as_deref();

    let overview_val = api_request(
        resolved,
        "GET",
        &format!("/v1/projects/{pid}/overview"),
        &auth.token,
        None,
        None,
        sp,
    )?;
    let overview: TuiOverviewWire = serde_json::from_value(overview_val)
        .map_err(|e| CliError::msg(format!("parse overview: {e}")))?;

    let questions_val = api_request(
        resolved,
        "GET",
        &format!("/v1/projects/{pid}/questions"),
        &auth.token,
        None,
        None,
        sp,
    )?;
    let questions: Vec<Question> = serde_json::from_value(questions_val)
        .map_err(|e| CliError::msg(format!("parse questions: {e}")))?;

    let decisions_val = api_request(
        resolved,
        "GET",
        &format!("/v1/projects/{pid}/decisions"),
        &auth.token,
        None,
        None,
        sp,
    )?;
    let decisions: Vec<Decision> = serde_json::from_value(decisions_val)
        .map_err(|e| CliError::msg(format!("parse decisions: {e}")))?;

    let agents_val = api_request(
        resolved,
        "GET",
        &format!("/v1/projects/{pid}/agents"),
        &auth.token,
        None,
        None,
        sp,
    )?;
    let agents: Vec<AgentRosterWire> = serde_json::from_value(agents_val)
        .map_err(|e| CliError::msg(format!("parse agents: {e}")))?;

    let events_val = api_request(
        resolved,
        "GET",
        &format!("/v1/projects/{pid}/events?limit={EVENTS_LIMIT}&order=desc"),
        &auth.token,
        None,
        None,
        sp,
    )?;
    let events: Vec<EventEnvelope> = serde_json::from_value(events_val)
        .map_err(|e| CliError::msg(format!("parse events: {e}")))?;

    Ok(TuiSnapshot {
        project: overview.project,
        tasks: overview.tasks,
        questions,
        decisions,
        agents,
        events,
        fetched_at_ms: clock::now_ms(),
    })
}

fn spawn_refresher(
    resolved: ResolvedProject,
    auth: ActiveAuth,
    refresh_secs: u64,
) -> (mpsc::Sender<RefreshCmd>, mpsc::Receiver<FetchResult>) {
    let (cmd_tx, cmd_rx) = mpsc::channel::<RefreshCmd>();
    let (data_tx, data_rx) = mpsc::channel::<FetchResult>();
    let interval = Duration::from_secs(refresh_secs.max(1));

    thread::spawn(move || {
        loop {
            let msg = match fetch_snapshot(&resolved, &auth) {
                Ok(snap) => FetchResult::Snapshot(Box::new(snap)),
                Err(err) => FetchResult::Error(err.message),
            };
            if data_tx.send(msg).is_err() {
                break;
            }

            match cmd_rx.recv_timeout(interval) {
                Ok(RefreshCmd::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(RefreshCmd::RefreshNow) => {
                    // Coalesce bursty refresh triggers.
                    while let Ok(cmd) = cmd_rx.try_recv() {
                        if matches!(cmd, RefreshCmd::Stop) {
                            return;
                        }
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
    });

    (cmd_tx, data_rx)
}

// ---------------------------------------------------------------------------
// Terminal RAII Guard
// ---------------------------------------------------------------------------

struct TerminalGuard {
    restored: bool,
}

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(err);
        }
        Ok(Self { restored: false })
    }

    fn restore(&mut self) {
        if !self.restored {
            let _ = disable_raw_mode();
            let _ = execute!(io::stdout(), LeaveAlternateScreen, Show);
            self.restored = true;
        }
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

fn install_panic_restore_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, Show);
        prev(info);
    }));
}

// ---------------------------------------------------------------------------
// TUI Application State
// ---------------------------------------------------------------------------

/// The 4 Mission Control panes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pane {
    Tasks,
    Questions,
    Decisions,
    Activity,
}

impl Pane {
    pub fn next(self) -> Self {
        match self {
            Self::Tasks => Self::Questions,
            Self::Questions => Self::Decisions,
            Self::Decisions => Self::Activity,
            Self::Activity => Self::Tasks,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Self::Tasks => Self::Activity,
            Self::Questions => Self::Tasks,
            Self::Decisions => Self::Questions,
            Self::Activity => Self::Decisions,
        }
    }
}

/// Centered scrollable detail popup for a selected item.
#[derive(Clone, Debug)]
pub struct DetailOverlay {
    pub title: String,
    pub lines: Vec<Line<'static>>,
    pub scroll: u16,
}

/// Interactive state for the 4-pane Mission Control TUI.
pub struct TuiApp {
    pub project_name_hint: String,
    pub project_slug_hint: String,
    pub server_url: String,
    pub snapshot: Option<TuiSnapshot>,
    pub active_pane: Pane,
    pub show_all: bool,
    pub tasks_state: ListState,
    pub questions_state: ListState,
    pub decisions_state: ListState,
    pub activity_state: ListState,
    pub detail: Option<DetailOverlay>,
    pub connection_error: Option<String>,
    pub refreshing: bool,
    pub should_quit: bool,
    pub now_ms_override: Option<i64>,
}

impl TuiApp {
    pub fn new(
        project_name: impl Into<String>,
        project_slug: impl Into<String>,
        server_url: impl Into<String>,
        show_all: bool,
    ) -> Self {
        Self {
            project_name_hint: project_name.into(),
            project_slug_hint: project_slug.into(),
            server_url: server_url.into(),
            snapshot: None,
            active_pane: Pane::Tasks,
            show_all,
            tasks_state: ListState::default(),
            questions_state: ListState::default(),
            decisions_state: ListState::default(),
            activity_state: ListState::default(),
            detail: None,
            connection_error: None,
            refreshing: true,
            should_quit: false,
            now_ms_override: None,
        }
    }

    fn now_ms(&self) -> i64 {
        self.now_ms_override.unwrap_or_else(clock::now_ms)
    }

    pub fn apply_snapshot(&mut self, snap: TuiSnapshot) {
        self.project_name_hint = snap.project.name.clone();
        self.project_slug_hint = snap.project.slug.clone();
        self.snapshot = Some(snap);
        self.connection_error = None;
        self.refreshing = false;
        self.clamp_selections();
    }

    pub fn apply_error(&mut self, message: String) {
        self.connection_error = Some(message);
        self.refreshing = false;
    }

    pub fn cycle_pane_next(&mut self) {
        self.active_pane = self.active_pane.next();
    }

    pub fn cycle_pane_prev(&mut self) {
        self.active_pane = self.active_pane.prev();
    }

    pub fn toggle_show_all(&mut self) {
        self.show_all = !self.show_all;
        self.clamp_selections();
    }

    pub fn visible_tasks(&self) -> Vec<&Task> {
        let Some(snap) = &self.snapshot else {
            return Vec::new();
        };
        let mut tasks: Vec<&Task> = snap
            .tasks
            .iter()
            .filter(|t| t.deleted_at_ms.is_none())
            .filter(|t| self.show_all || !t.status.is_terminal())
            .collect();
        tasks.sort_by_key(|t| {
            (
                task_status_sort_rank(t.status),
                t.priority,
                t.task_num,
                t.sub_num.unwrap_or(0),
            )
        });
        tasks
    }

    pub fn open_questions(&self) -> Vec<&Question> {
        let Some(snap) = &self.snapshot else {
            return Vec::new();
        };
        let mut qs: Vec<&Question> = snap
            .questions
            .iter()
            .filter(|q| q.state == QuestionState::Open)
            .collect();
        qs.sort_by_key(|q| (!q.blocking, q.priority, q.num));
        qs
    }

    pub fn sorted_decisions(&self) -> Vec<&Decision> {
        let Some(snap) = &self.snapshot else {
            return Vec::new();
        };
        let mut decs: Vec<&Decision> = snap.decisions.iter().collect();
        decs.sort_by_key(|d| std::cmp::Reverse(d.num));
        decs
    }

    pub fn recent_events(&self) -> &[EventEnvelope] {
        self.snapshot.as_ref().map_or(&[], |s| &s.events)
    }

    pub fn active_list_len(&self) -> usize {
        match self.active_pane {
            Pane::Tasks => self.visible_tasks().len(),
            Pane::Questions => self.open_questions().len(),
            Pane::Decisions => self.sorted_decisions().len(),
            Pane::Activity => self.recent_events().len(),
        }
    }

    fn active_list_state_mut(&mut self) -> &mut ListState {
        match self.active_pane {
            Pane::Tasks => &mut self.tasks_state,
            Pane::Questions => &mut self.questions_state,
            Pane::Decisions => &mut self.decisions_state,
            Pane::Activity => &mut self.activity_state,
        }
    }

    pub fn clamp_selections(&mut self) {
        let t_len = self.visible_tasks().len();
        let q_len = self.open_questions().len();
        let d_len = self.sorted_decisions().len();
        let e_len = self.recent_events().len();
        clamp_list_state(&mut self.tasks_state, t_len);
        clamp_list_state(&mut self.questions_state, q_len);
        clamp_list_state(&mut self.decisions_state, d_len);
        clamp_list_state(&mut self.activity_state, e_len);
    }

    pub fn select_next(&mut self) {
        let len = self.active_list_len();
        let state = self.active_list_state_mut();
        if len == 0 {
            state.select(None);
            return;
        }
        let next = match state.selected() {
            Some(i) => (i + 1).min(len - 1),
            None => 0,
        };
        state.select(Some(next));
    }

    pub fn select_prev(&mut self) {
        let len = self.active_list_len();
        let state = self.active_list_state_mut();
        if len == 0 {
            state.select(None);
            return;
        }
        let prev = match state.selected() {
            Some(i) => i.saturating_sub(1),
            None => 0,
        };
        state.select(Some(prev));
    }

    pub fn select_first(&mut self) {
        let len = self.active_list_len();
        let state = self.active_list_state_mut();
        state.select((len > 0).then_some(0));
    }

    pub fn select_last(&mut self) {
        let len = self.active_list_len();
        let state = self.active_list_state_mut();
        state.select(len.checked_sub(1));
    }

    pub fn open_detail(&mut self) {
        let Some(snap) = &self.snapshot else {
            return;
        };
        let overlay = match self.active_pane {
            Pane::Tasks => {
                let tasks = self.visible_tasks();
                let idx = self.tasks_state.selected().unwrap_or(0);
                tasks.get(idx).map(|t| build_task_detail(t, snap))
            }
            Pane::Questions => {
                let qs = self.open_questions();
                let idx = self.questions_state.selected().unwrap_or(0);
                qs.get(idx).map(|q| build_question_detail(q, snap))
            }
            Pane::Decisions => {
                let decs = self.sorted_decisions();
                let idx = self.decisions_state.selected().unwrap_or(0);
                decs.get(idx).map(|d| build_decision_detail(d, snap))
            }
            Pane::Activity => {
                let events = self.recent_events();
                let idx = self.activity_state.selected().unwrap_or(0);
                events
                    .get(idx)
                    .map(|ev| build_event_detail(ev, snap, self.now_ms()))
            }
        };
        if let Some(ov) = overlay {
            self.detail = Some(ov);
        }
    }

    pub fn close_detail(&mut self) {
        self.detail = None;
    }

    pub fn scroll_detail_down(&mut self, lines: u16) {
        if let Some(d) = &mut self.detail {
            let max_scroll = u16::try_from(d.lines.len().saturating_sub(1)).unwrap_or(u16::MAX);
            d.scroll = d.scroll.saturating_add(lines).min(max_scroll);
        }
    }

    pub fn scroll_detail_up(&mut self, lines: u16) {
        if let Some(d) = &mut self.detail {
            d.scroll = d.scroll.saturating_sub(lines);
        }
    }

    /// Process a key event. Returns `true` if a manual refresh was requested.
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.kind != KeyEventKind::Press {
            return false;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.should_quit = true;
            return false;
        }

        if self.detail.is_some() {
            match key.code {
                KeyCode::Esc | KeyCode::Left | KeyCode::Enter => self.close_detail(),
                KeyCode::Char('q') => self.should_quit = true,
                KeyCode::Char('j') | KeyCode::Down => self.scroll_detail_down(1),
                KeyCode::Char('k') | KeyCode::Up => self.scroll_detail_up(1),
                KeyCode::PageDown => self.scroll_detail_down(10),
                KeyCode::PageUp => self.scroll_detail_up(10),
                KeyCode::Char('g') | KeyCode::Home => {
                    if let Some(d) = &mut self.detail {
                        d.scroll = 0;
                    }
                }
                _ => {}
            }
            return false;
        }

        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
                false
            }
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => {
                self.cycle_pane_next();
                false
            }
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => {
                self.cycle_pane_prev();
                false
            }
            KeyCode::Char('1') => {
                self.active_pane = Pane::Tasks;
                false
            }
            KeyCode::Char('2') => {
                self.active_pane = Pane::Questions;
                false
            }
            KeyCode::Char('3') => {
                self.active_pane = Pane::Decisions;
                false
            }
            KeyCode::Char('4') => {
                self.active_pane = Pane::Activity;
                false
            }
            KeyCode::Char('j') | KeyCode::Down => {
                self.select_next();
                false
            }
            KeyCode::Char('k') | KeyCode::Up => {
                self.select_prev();
                false
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.select_first();
                false
            }
            KeyCode::Char('G') | KeyCode::End => {
                self.select_last();
                false
            }
            KeyCode::Enter => {
                self.open_detail();
                false
            }
            KeyCode::Char('a') => {
                self.toggle_show_all();
                false
            }
            KeyCode::Char('r') => {
                self.refreshing = true;
                true
            }
            _ => false,
        }
    }

    // -----------------------------------------------------------------------
    // Rendering
    // -----------------------------------------------------------------------

    pub fn render(&mut self, frame: &mut Frame) {
        let area = frame.area();
        let has_alert_banner = self.is_paused() || self.connection_error.is_some();

        let vertical = if has_alert_banner {
            Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(3),
                    Constraint::Length(1),
                    Constraint::Min(6),
                ])
                .split(area)
        } else {
            Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(3), Constraint::Min(6)])
                .split(area)
        };

        self.render_status_bar(frame, vertical[0]);

        let grid_area = if has_alert_banner {
            self.render_alert_banner(frame, vertical[1]);
            vertical[2]
        } else {
            vertical[1]
        };

        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
            .split(grid_area);

        let top_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(55), Constraint::Percentage(45)])
            .split(rows[0]);

        let bottom_cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(45), Constraint::Percentage(55)])
            .split(rows[1]);

        self.render_tasks_pane(frame, top_cols[0]);
        self.render_questions_pane(frame, top_cols[1]);
        self.render_decisions_pane(frame, bottom_cols[0]);
        self.render_activity_pane(frame, bottom_cols[1]);

        if let Some(detail) = &self.detail {
            render_detail_overlay(frame, area, detail);
        }
    }

    fn is_paused(&self) -> bool {
        self.snapshot.as_ref().is_some_and(|s| s.project.paused)
    }

    fn render_status_bar(&self, frame: &mut Frame, area: Rect) {
        let now_ms = self.now_ms();

        // Line 1: Project name & slug, task rollup, open questions, last updated
        let (done_count, total_count) = match &self.snapshot {
            Some(snap) => {
                let non_deleted: Vec<&Task> = snap
                    .tasks
                    .iter()
                    .filter(|t| t.deleted_at_ms.is_none())
                    .collect();
                let done = non_deleted
                    .iter()
                    .filter(|t| t.status == TaskStatus::Done)
                    .count();
                (done, non_deleted.len())
            }
            None => (0, 0),
        };
        let pct = (done_count * 100).checked_div(total_count).unwrap_or(0);
        let open_q_count = self.open_questions().len();

        let updated_str = match (&self.snapshot, self.refreshing) {
            (Some(snap), true) => format!(
                "updating… (last {})",
                format_relative_time(now_ms, snap.fetched_at_ms)
            ),
            (Some(snap), false) => format!(
                "updated {} ago",
                format_relative_time(now_ms, snap.fetched_at_ms)
            ),
            (None, true) => "connecting…".to_string(),
            (None, false) => "disconnected".to_string(),
        };

        let mut line1 = vec![
            Span::styled(
                format!(" {} ", self.project_name_hint),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("({})", self.project_slug_hint),
                Style::default().fg(Color::DarkGray),
            ),
            Span::raw("  │  "),
            Span::styled(
                format!("Tasks {done_count}/{total_count} ({pct}%)"),
                Style::default()
                    .fg(Color::Green)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw("  │  "),
            Span::styled(
                format!("Open Q: {open_q_count}"),
                Style::default()
                    .fg(if open_q_count > 0 {
                        Color::Yellow
                    } else {
                        Color::DarkGray
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ];

        if self.is_paused() {
            line1.push(Span::raw("  "));
            line1.push(Span::styled(
                " PAUSED ",
                Style::default()
                    .fg(Color::White)
                    .bg(Color::Red)
                    .add_modifier(Modifier::BOLD),
            ));
        }

        line1.push(Span::raw("  │  "));
        line1.push(Span::styled(
            updated_str,
            Style::default().fg(Color::DarkGray),
        ));

        // Line 2: Active / online agents with presence dot & color
        let mut line2 = vec![Span::styled(
            " Agents: ",
            Style::default()
                .fg(Color::Gray)
                .add_modifier(Modifier::BOLD),
        )];
        match &self.snapshot {
            Some(snap) if !snap.agents.is_empty() => {
                for (i, entry) in snap.agents.iter().enumerate() {
                    if i > 0 {
                        line2.push(Span::raw("  "));
                    }
                    let presence = entry
                        .telemetry
                        .as_ref()
                        .map_or(PresenceState::Offline, |t| t.presence_state);
                    let (dot, dot_color) = presence_indicator(presence);
                    line2.push(Span::styled(dot, Style::default().fg(dot_color)));
                    line2.push(Span::raw(" "));
                    line2.push(Span::styled(
                        format!("@{}", entry.agent.handle),
                        Style::default()
                            .fg(Color::White)
                            .add_modifier(Modifier::BOLD),
                    ));
                    line2.push(Span::styled(
                        format!(" [{}]", entry.agent.role_profile.as_str()),
                        Style::default().fg(Color::DarkGray),
                    ));
                }
            }
            Some(_) => {
                line2.push(Span::styled(
                    "(no active agents)",
                    Style::default().fg(Color::DarkGray),
                ));
            }
            None => {
                line2.push(Span::styled(
                    format!("loading from {}…", self.server_url),
                    Style::default().fg(Color::DarkGray),
                ));
            }
        }

        // Line 3: Keybinding hint bar
        let filter_label = if self.show_all { "all" } else { "open" };
        let line3 = vec![
            Span::styled(
                " Tab:pane  j/k:scroll  Enter:details  a:all/open  r:refresh  q:quit",
                Style::default().fg(Color::Yellow),
            ),
            Span::styled(
                format!("   [tasks: {filter_label}]"),
                Style::default().fg(Color::DarkGray),
            ),
        ];

        let paragraph = Paragraph::new(vec![
            Line::from(line1),
            Line::from(line2),
            Line::from(line3),
        ]);
        frame.render_widget(paragraph, area);
    }

    fn render_alert_banner(&self, frame: &mut Frame, area: Rect) {
        let mut parts: Vec<Span<'static>> = Vec::new();
        if let Some(snap) = &self.snapshot
            && snap.project.paused
        {
            let reason = snap
                .project
                .paused_reason
                .as_deref()
                .filter(|r| !r.trim().is_empty())
                .unwrap_or("project execution is paused");
            parts.push(Span::styled(
                format!(" ⚠ PAUSED: {reason} "),
                Style::default()
                    .fg(Color::White)
                    .bg(Color::Red)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        if let Some(err) = &self.connection_error {
            if !parts.is_empty() {
                parts.push(Span::raw("  "));
            }
            let compact = collapse_whitespace(err);
            parts.push(Span::styled(
                format!(" ⚠ CONNECTION ERROR: {compact} "),
                Style::default()
                    .fg(Color::Black)
                    .bg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ));
        }
        let banner = Paragraph::new(Line::from(parts));
        frame.render_widget(banner, area);
    }

    fn render_tasks_pane(&mut self, frame: &mut Frame, area: Rect) {
        let active = self.active_pane == Pane::Tasks;
        let visible = self.visible_tasks();
        let total = self.snapshot.as_ref().map_or(0, |s| {
            s.tasks.iter().filter(|t| t.deleted_at_ms.is_none()).count()
        });
        let filter_tag = if self.show_all { "all" } else { "open" };
        let title = format!(" 1. Tasks ({}/{}) [{filter_tag}] ", visible.len(), total);

        let items: Vec<ListItem> = if visible.is_empty() {
            vec![ListItem::new(Span::styled(
                "  (no tasks)",
                Style::default().fg(Color::DarkGray),
            ))]
        } else {
            let snap = self.snapshot.as_ref();
            visible
                .iter()
                .map(|t| {
                    let (tag, color) = task_status_badge(t.status);
                    let mut spans = vec![
                        Span::styled(
                            format!("{:<6} ", t.code),
                            Style::default()
                                .fg(Color::White)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(format!("[{tag}] "), Style::default().fg(color)),
                        Span::styled(
                            format!("P{} ", t.priority),
                            Style::default().fg(priority_color(t.priority)),
                        ),
                        Span::styled(
                            format!("{:>3}% ", t.effective_pct()),
                            Style::default().fg(Color::DarkGray),
                        ),
                        Span::raw(t.title.clone()),
                    ];
                    if t.status == TaskStatus::InProgress
                        && let Some(assignee) = &t.assignee_principal_id
                        && let Some(s) = snap
                    {
                        spans.push(Span::raw(" "));
                        spans.push(Span::styled(
                            s.resolve_handle(&assignee.0),
                            Style::default().fg(Color::Cyan),
                        ));
                    }
                    ListItem::new(Line::from(spans))
                })
                .collect()
        };

        let list = List::new(items)
            .block(pane_block(title, active))
            .highlight_style(highlight_style(active))
            .highlight_symbol(if active { "▸ " } else { "  " });
        frame.render_stateful_widget(list, area, &mut self.tasks_state);
    }

    fn render_questions_pane(&mut self, frame: &mut Frame, area: Rect) {
        let active = self.active_pane == Pane::Questions;
        let questions = self.open_questions();
        let title = format!(" 2. Open Questions ({}) ", questions.len());

        let items: Vec<ListItem> = if questions.is_empty() {
            vec![ListItem::new(Span::styled(
                "  (no open questions)",
                Style::default().fg(Color::DarkGray),
            ))]
        } else {
            questions
                .iter()
                .map(|q| {
                    let mut spans = vec![Span::styled(
                        format!("{:<4} ", q.code()),
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    )];
                    if q.blocking {
                        spans.push(Span::styled(
                            "[BLOCKING] ",
                            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
                        ));
                    }
                    spans.push(Span::styled(
                        format!("P{} ", q.priority),
                        Style::default().fg(priority_color(q.priority)),
                    ));
                    spans.push(Span::raw(q.title.clone()));
                    if let Some(pick) = &q.current_pick {
                        let sure = q
                            .current_pick_sure
                            .map_or_else(String::new, |s| format!(" ({s}%)"));
                        spans.push(Span::styled(
                            format!(" → {pick}{sure}"),
                            Style::default().fg(Color::Cyan),
                        ));
                    }
                    ListItem::new(Line::from(spans))
                })
                .collect()
        };

        let list = List::new(items)
            .block(pane_block(title, active))
            .highlight_style(highlight_style(active))
            .highlight_symbol(if active { "▸ " } else { "  " });
        frame.render_stateful_widget(list, area, &mut self.questions_state);
    }

    fn render_decisions_pane(&mut self, frame: &mut Frame, area: Rect) {
        let active = self.active_pane == Pane::Decisions;
        let decisions = self.sorted_decisions();
        let title = format!(" 3. Decisions ({}) ", decisions.len());

        let items: Vec<ListItem> = if decisions.is_empty() {
            vec![ListItem::new(Span::styled(
                "  (no decisions)",
                Style::default().fg(Color::DarkGray),
            ))]
        } else {
            decisions
                .iter()
                .map(|d| {
                    let status_color = decision_status_color(d.status);
                    let spans = vec![
                        Span::styled(
                            format!("{:<4} ", d.code()),
                            Style::default()
                                .fg(Color::Magenta)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            format!("[{}] ", d.status.as_str()),
                            Style::default().fg(status_color),
                        ),
                        Span::raw(d.title.clone()),
                    ];
                    ListItem::new(Line::from(spans))
                })
                .collect()
        };

        let list = List::new(items)
            .block(pane_block(title, active))
            .highlight_style(highlight_style(active))
            .highlight_symbol(if active { "▸ " } else { "  " });
        frame.render_stateful_widget(list, area, &mut self.decisions_state);
    }

    fn render_activity_pane(&mut self, frame: &mut Frame, area: Rect) {
        let active = self.active_pane == Pane::Activity;
        let events = self.recent_events();
        let now_ms = self.now_ms();
        let title = format!(" 4. Recent Activity ({}) ", events.len());

        let items: Vec<ListItem> = if events.is_empty() {
            vec![ListItem::new(Span::styled(
                "  (no recent activity)",
                Style::default().fg(Color::DarkGray),
            ))]
        } else {
            let snap = self.snapshot.as_ref();
            events
                .iter()
                .map(|ev| {
                    let rel = format_relative_time(now_ms, ev.created_at_ms);
                    let actor = snap.map_or_else(
                        || short_principal_id(&ev.actor_principal_id.0),
                        |s| s.resolve_handle(&ev.actor_principal_id.0),
                    );
                    let summary = format_event_summary(ev);
                    let mut spans = vec![
                        Span::styled(format!("{rel:>4} "), Style::default().fg(Color::DarkGray)),
                        Span::styled(format!("{actor} "), Style::default().fg(Color::Cyan)),
                        Span::styled(ev.kind.clone(), Style::default().fg(Color::Yellow)),
                    ];
                    if !summary.is_empty() {
                        spans.push(Span::raw(" "));
                        spans.push(Span::raw(summary));
                    }
                    ListItem::new(Line::from(spans))
                })
                .collect()
        };

        let list = List::new(items)
            .block(pane_block(title, active))
            .highlight_style(highlight_style(active))
            .highlight_symbol(if active { "▸ " } else { "  " });
        frame.render_stateful_widget(list, area, &mut self.activity_state);
    }
}

// ---------------------------------------------------------------------------
// Detail Builders & Overlay Renderer
// ---------------------------------------------------------------------------

fn kv_line(label: &str, value: impl Into<String>, color: Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            format!("{label}: "),
            Style::default()
                .fg(Color::Gray)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(value.into(), Style::default().fg(color)),
    ])
}

fn section_header(title: &str) -> Line<'static> {
    Line::from(Span::styled(
        format!("── {title} ──"),
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    ))
}

fn push_multiline_text(lines: &mut Vec<Line<'static>>, text: &str) {
    for raw in text.lines() {
        lines.push(Line::from(raw.to_string()));
    }
}

fn build_task_detail(t: &Task, snap: &TuiSnapshot) -> DetailOverlay {
    let mut lines = vec![
        kv_line("Code", t.code.clone(), Color::Cyan),
        kv_line("Title", t.title.clone(), Color::White),
        kv_line(
            "Status",
            format!("{} ({}%)", t.status.as_str(), t.effective_pct()),
            task_status_badge(t.status).1,
        ),
        kv_line(
            "Priority / Size",
            format!("P{} · {}", t.priority, t.size.as_str()),
            priority_color(t.priority),
        ),
    ];

    if let Some(assignee) = &t.assignee_principal_id {
        lines.push(kv_line(
            "Assignee",
            snap.resolve_handle(&assignee.0),
            Color::Cyan,
        ));
    }
    if let Some(branch) = &t.branch {
        lines.push(kv_line("Branch", branch.clone(), Color::Green));
    }
    if let Some(sha) = &t.commit_sha {
        lines.push(kv_line("Commit", sha.clone(), Color::Green));
    }
    if let Some(pr) = &t.pr_url {
        lines.push(kv_line("PR", pr.clone(), Color::Blue));
    }
    if !t.area_tags.is_empty() {
        lines.push(kv_line("Areas", t.area_tags.join(", "), Color::Magenta));
    }
    if let Some(msg) = &t.status_msg
        && !msg.trim().is_empty()
    {
        lines.push(Line::from(""));
        lines.push(section_header("Status Message"));
        push_multiline_text(&mut lines, msg);
    }
    if let Some(stall) = &t.stall_reason
        && !stall.trim().is_empty()
    {
        lines.push(Line::from(""));
        lines.push(section_header("Stall Reason"));
        lines.push(Line::from(Span::styled(
            stall.clone(),
            Style::default().fg(Color::Red),
        )));
    }
    if !t.description.trim().is_empty() {
        lines.push(Line::from(""));
        lines.push(section_header("Description"));
        push_multiline_text(&mut lines, &t.description);
    }

    DetailOverlay {
        title: format!(" Task {} — {} ", t.code, t.title),
        lines,
        scroll: 0,
    }
}

fn build_question_detail(q: &Question, snap: &TuiSnapshot) -> DetailOverlay {
    let mut lines = vec![
        kv_line("Code", q.code(), Color::Yellow),
        kv_line("Title", q.title.clone(), Color::White),
        kv_line("State", q.state.as_str().to_string(), Color::Cyan),
        kv_line(
            "Priority",
            if q.blocking {
                format!("P{} [BLOCKING]", q.priority)
            } else {
                format!("P{}", q.priority)
            },
            if q.blocking {
                Color::Red
            } else {
                priority_color(q.priority)
            },
        ),
    ];

    if let Some(asked_by) = &q.asked_by {
        lines.push(kv_line(
            "Asked By",
            snap.resolve_handle(&asked_by.0),
            Color::Cyan,
        ));
    }
    if let Some(pick) = &q.current_pick {
        let sure = q
            .current_pick_sure
            .map_or_else(String::new, |s| format!(" ({s}% sure)"));
        let by = q.current_pick_by.as_ref().map_or_else(String::new, |p| {
            format!(" by {}", snap.resolve_handle(&p.0))
        });
        lines.push(kv_line(
            "Current Pick",
            format!("{pick}{sure}{by}"),
            Color::Green,
        ));
    }
    if !q.options.is_empty() {
        lines.push(Line::from(""));
        lines.push(section_header("Options"));
        for opt in &q.options {
            lines.push(Line::from(format!("• {opt}")));
        }
    }
    if !q.why.trim().is_empty() {
        lines.push(Line::from(""));
        lines.push(section_header("Why"));
        push_multiline_text(&mut lines, &q.why);
    }
    if !q.body.trim().is_empty() {
        lines.push(Line::from(""));
        lines.push(section_header("Details"));
        push_multiline_text(&mut lines, &q.body);
    }
    if let Some(ans) = &q.answer_summary
        && !ans.trim().is_empty()
    {
        lines.push(Line::from(""));
        lines.push(section_header("Answer"));
        push_multiline_text(&mut lines, ans);
    }
    if let Some(reason) = &q.retire_reason
        && !reason.trim().is_empty()
    {
        lines.push(Line::from(""));
        lines.push(section_header("Retire Reason"));
        push_multiline_text(&mut lines, reason);
    }

    DetailOverlay {
        title: format!(" Question {} — {} ", q.code(), q.title),
        lines,
        scroll: 0,
    }
}

fn build_decision_detail(d: &Decision, snap: &TuiSnapshot) -> DetailOverlay {
    let mut lines = vec![
        kv_line("Code", d.code(), Color::Magenta),
        kv_line("Title", d.title.clone(), Color::White),
        kv_line(
            "Status",
            d.status.as_str().to_string(),
            decision_status_color(d.status),
        ),
    ];

    if let Some(by) = &d.decided_by {
        lines.push(kv_line(
            "Decided By",
            snap.resolve_handle(&by.0),
            Color::Cyan,
        ));
    }
    if let Some(sup) = &d.superseded_by_decision_id {
        lines.push(kv_line("Superseded By", sup.0.clone(), Color::Yellow));
    }
    if !d.body.trim().is_empty() {
        lines.push(Line::from(""));
        lines.push(section_header("Rationale / Body"));
        push_multiline_text(&mut lines, &d.body);
    }
    if !d.alternatives.is_empty() {
        lines.push(Line::from(""));
        lines.push(section_header("Alternatives Considered"));
        for alt in &d.alternatives {
            lines.push(Line::from(format!("• {alt}")));
        }
    }

    DetailOverlay {
        title: format!(" Decision {} — {} ", d.code(), d.title),
        lines,
        scroll: 0,
    }
}

fn build_event_detail(ev: &EventEnvelope, snap: &TuiSnapshot, now_ms: i64) -> DetailOverlay {
    let mut lines = vec![
        kv_line("Sequence", format!("#{}", ev.seq), Color::DarkGray),
        kv_line("Kind", ev.kind.clone(), Color::Yellow),
        kv_line(
            "When",
            format!(
                "{} ago (ms={})",
                format_relative_time(now_ms, ev.created_at_ms),
                ev.created_at_ms
            ),
            Color::White,
        ),
        kv_line(
            "Actor",
            format!(
                "{} ({})",
                snap.resolve_handle(&ev.actor_principal_id.0),
                ev.actor_principal_id.0
            ),
            Color::Cyan,
        ),
    ];

    if let Some(ek) = &ev.entity_kind {
        let eid = ev.entity_id.as_deref().unwrap_or("-");
        lines.push(kv_line("Entity", format!("{ek}: {eid}"), Color::Magenta));
    }
    lines.push(Line::from(""));
    lines.push(section_header("Payload"));
    let pretty =
        serde_json::to_string_pretty(&ev.payload).unwrap_or_else(|_| ev.payload.to_string());
    push_multiline_text(&mut lines, &pretty);

    DetailOverlay {
        title: format!(" Event #{} — {} ", ev.seq, ev.kind),
        lines,
        scroll: 0,
    }
}

fn render_detail_overlay(frame: &mut Frame, area: Rect, detail: &DetailOverlay) {
    let popup = centered_rect(82, 78, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .title(Span::styled(
            detail.title.clone(),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ))
        .title_bottom(Line::from(Span::styled(
            " j/k:scroll  PgUp/PgDn:page  Esc/Left/Enter:close ",
            Style::default().fg(Color::DarkGray),
        )))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(Color::Yellow));

    let paragraph = Paragraph::new(detail.lines.clone())
        .block(block)
        .wrap(Wrap { trim: false })
        .scroll((detail.scroll, 0));
    frame.render_widget(paragraph, popup);
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

// ---------------------------------------------------------------------------
// Formatting & Styling Helpers
// ---------------------------------------------------------------------------

fn pane_block(title: String, active: bool) -> Block<'static> {
    let (border_color, title_style) = if active {
        (
            Color::Cyan,
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        (Color::DarkGray, Style::default().fg(Color::Gray))
    };
    Block::default()
        .title(Span::styled(title, title_style))
        .borders(Borders::ALL)
        .border_style(Style::default().fg(border_color))
}

fn highlight_style(active: bool) -> Style {
    if active {
        Style::default()
            .bg(Color::DarkGray)
            .fg(Color::White)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    }
}

fn clamp_list_state(state: &mut ListState, len: usize) {
    if len == 0 {
        state.select(None);
    } else {
        let idx = state.selected().unwrap_or(0).min(len - 1);
        state.select(Some(idx));
    }
}

fn task_status_sort_rank(status: TaskStatus) -> u8 {
    match status {
        TaskStatus::InProgress => 0,
        TaskStatus::Stalled => 1,
        TaskStatus::InReview => 2,
        TaskStatus::Failed => 3,
        TaskStatus::Defined => 4,
        TaskStatus::Done => 5,
        TaskStatus::Cancelled => 6,
    }
}

fn task_status_badge(status: TaskStatus) -> (&'static str, Color) {
    match status {
        TaskStatus::InProgress => ("IN_PROGRESS", Color::Cyan),
        TaskStatus::Stalled => ("STALLED", Color::Red),
        TaskStatus::InReview => ("IN_REVIEW", Color::Yellow),
        TaskStatus::Failed => ("FAILED", Color::LightRed),
        TaskStatus::Defined => ("DEFINED", Color::Gray),
        TaskStatus::Done => ("DONE", Color::Green),
        TaskStatus::Cancelled => ("CANCELLED", Color::DarkGray),
    }
}

fn priority_color(priority: u8) -> Color {
    match priority {
        0 => Color::Red,
        1 => Color::Yellow,
        2 => Color::White,
        _ => Color::DarkGray,
    }
}

fn decision_status_color(status: DecisionStatus) -> Color {
    match status {
        DecisionStatus::Accepted => Color::Green,
        DecisionStatus::Proposed => Color::Yellow,
        DecisionStatus::Superseded => Color::DarkGray,
        DecisionStatus::Rejected => Color::Red,
    }
}

fn presence_indicator(state: PresenceState) -> (&'static str, Color) {
    match state {
        PresenceState::Active => ("●", Color::Green),
        PresenceState::Listening => ("●", Color::Cyan),
        PresenceState::AwaitingApproval => ("◉", Color::Yellow),
        PresenceState::PullOnly => ("○", Color::Blue),
        PresenceState::Offline => ("○", Color::DarkGray),
    }
}

/// Format an elapsed duration between `now_ms` and `ts_ms` as a compact relative timestamp.
pub fn format_relative_time(now_ms: i64, ts_ms: i64) -> String {
    let diff_secs = (now_ms.saturating_sub(ts_ms) / 1_000).max(0);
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

fn collapse_whitespace(input: &str) -> String {
    input.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(input: &str, max_chars: usize) -> String {
    let mut chars = input.chars();
    let taken: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{taken}…")
    } else {
        taken
    }
}

/// Extract a concise single-line summary from an `EventEnvelope`.
pub fn format_event_summary(ev: &EventEnvelope) -> String {
    let Some(obj) = ev.payload.as_object() else {
        return ev.entity_id.clone().unwrap_or_default();
    };

    let mut parts: Vec<String> = Vec::new();

    if let Some(code) = obj
        .get("code")
        .or_else(|| obj.get("task_code"))
        .or_else(|| obj.get("question_code"))
        .or_else(|| obj.get("decision_code"))
        .and_then(|v| v.as_str())
    {
        parts.push(code.to_string());
    } else if let Some(num) = obj.get("num").and_then(|v| v.as_u64()) {
        let prefix = match ev.entity_kind.as_deref() {
            Some("question") => "Q",
            Some("decision") => "D",
            Some("epic") => "E",
            Some("milestone") => "MS",
            _ => "#",
        };
        parts.push(format!("{prefix}{num}"));
    }

    if let Some(pct) = obj.get("pct").and_then(|v| v.as_u64()) {
        parts.push(format!("{pct}%"));
    }

    if let Some(status) = obj
        .get("to_status")
        .or_else(|| obj.get("status"))
        .or_else(|| obj.get("state"))
        .and_then(|v| v.as_str())
    {
        parts.push(format!("[{status}]"));
    }

    if let Some(text) = obj
        .get("title")
        .or_else(|| obj.get("status_msg"))
        .or_else(|| obj.get("msg"))
        .or_else(|| obj.get("reason"))
        .or_else(|| obj.get("answer_summary"))
        .or_else(|| obj.get("summary"))
        .or_else(|| obj.get("pick_text"))
        .or_else(|| obj.get("note"))
        .or_else(|| obj.get("handle"))
        .or_else(|| obj.get("branch"))
        .or_else(|| obj.get("body"))
        .and_then(|v| v.as_str())
    {
        let clean = collapse_whitespace(text);
        if !clean.is_empty() {
            parts.push(truncate_chars(&clean, 60));
        }
    }

    if parts.is_empty()
        && let Some(eid) = &ev.entity_id
    {
        parts.push(eid.clone());
    }

    parts.join(" ")
}

// ---------------------------------------------------------------------------
// Public Entrypoint
// ---------------------------------------------------------------------------

/// Launch the interactive read-only Terminal TUI viewer over HTTP.
pub fn run_tui(
    resolved: ResolvedProject,
    auth: ActiveAuth,
    refresh_secs: u64,
    show_all: bool,
) -> CliResult<()> {
    if !io::stdout().is_terminal() {
        return Err(CliError::msg(
            "`estado tui` requires an interactive TTY terminal",
        ));
    }

    let mut app = TuiApp::new(
        resolved.name.clone(),
        resolved.slug.clone(),
        resolved.server.server_url.clone(),
        show_all,
    );

    let (cmd_tx, data_rx) = spawn_refresher(resolved, auth, refresh_secs);

    install_panic_restore_hook();
    let _guard =
        TerminalGuard::enter().map_err(|e| CliError::msg(format!("init terminal: {e}")))?;

    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal =
        Terminal::new(backend).map_err(|e| CliError::msg(format!("create terminal: {e}")))?;
    terminal
        .clear()
        .map_err(|e| CliError::msg(format!("clear terminal: {e}")))?;

    let tick = Duration::from_millis(UI_TICK_MS);

    let run_res: CliResult<()> = loop {
        // Drain any background refresh updates without blocking the UI loop.
        while let Ok(msg) = data_rx.try_recv() {
            match msg {
                FetchResult::Snapshot(snap) => app.apply_snapshot(*snap),
                FetchResult::Error(err) => app.apply_error(err),
            }
        }

        if let Err(e) = terminal.draw(|f| app.render(f)) {
            break Err(CliError::msg(format!("draw frame: {e}")));
        }

        if app.should_quit {
            break Ok(());
        }

        match event::poll(tick) {
            Ok(true) => match event::read() {
                Ok(Event::Key(key)) => {
                    if app.handle_key(key) {
                        let _ = cmd_tx.send(RefreshCmd::RefreshNow);
                    }
                }
                Ok(_) => {}
                Err(e) => break Err(CliError::msg(format!("read terminal event: {e}"))),
            },
            Ok(false) => {}
            Err(e) => break Err(CliError::msg(format!("poll terminal event: {e}"))),
        }
    };

    let _ = cmd_tx.send(RefreshCmd::Stop);
    run_res
}

// ---------------------------------------------------------------------------
// Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use estado_core::domain::{CodeMode, InboundTrustPolicy, TaskSize};
    use estado_core::identity::{AgentRoleProfile, DeliveryMode, PoolMode, QuotaState};
    use estado_core::ids::{DecisionId, EventId, PrincipalId, ProjectId, QuestionId, TaskId};
    use ratatui::backend::TestBackend;
    use serde_json::json;

    fn sample_project(paused: bool) -> Project {
        Project {
            id: ProjectId("prj_test".into()),
            slug: "estado".into(),
            name: "Estado v2".into(),
            description: "Collaborative project state".into(),
            root_path: None,
            git_remote: None,
            code_mode: CodeMode::LocalGit,
            paused,
            paused_reason: paused.then(|| "Emergency brake test".into()),
            paused_at_ms: paused.then_some(1_700_000_000_000),
            patrol_interval_secs: 60,
            inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
            max_gate_retries: 2,
            version: 1,
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
        }
    }

    fn sample_task(num: u32, status: TaskStatus, priority: u8, pct: u8, title: &str) -> Task {
        Task {
            id: TaskId(format!("tsk_{num}")),
            project_id: ProjectId("prj_test".into()),
            epic_id: None,
            milestone_id: None,
            parent_task_id: None,
            task_num: num,
            sub_num: None,
            code: format!("{num}"),
            title: title.into(),
            description: format!("Detailed description for task {num}"),
            status,
            priority,
            size: TaskSize::M,
            area_tags: vec!["cli".into()],
            pct,
            status_msg: Some("Implementing TUI panes".into()),
            stall_reason: (status == TaskStatus::Stalled).then(|| "Waiting on Q1".into()),
            stall_question_id: None,
            assignee_principal_id: (status == TaskStatus::InProgress)
                .then(|| PrincipalId("prn_worker1".into())),
            created_by_principal_id: None,
            active_ms_accum: 0,
            blocked_ms_accum: 0,
            pace_drift_level: 0,
            branch: Some("feat/tui".into()),
            commit_sha: None,
            pr_url: None,
            no_commit: false,
            review_cycle: 0,
            harness_retry_count: 0,
            completed_at_ms: None,
            deleted_at_ms: None,
            version: 1,
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_050_000,
        }
    }

    fn sample_question(num: u32, blocking: bool, state: QuestionState) -> Question {
        Question {
            id: QuestionId(format!("qst_{num}")),
            project_id: ProjectId("prj_test".into()),
            num,
            task_id: None,
            epic_id: None,
            title: format!("Question {num} title"),
            why: "Need architectural alignment".into(),
            body: "Full question body explaining options".into(),
            options: vec!["Option A".into(), "Option B".into()],
            state,
            priority: 1,
            blocking,
            current_pick: Some("Option A".into()),
            current_pick_sure: Some(85),
            current_pick_by: Some(PrincipalId("prn_worker1".into())),
            answer_summary: None,
            answered_by: None,
            retire_reason: None,
            asked_by: Some(PrincipalId("prn_worker1".into())),
            version: 1,
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
            resolved_at_ms: None,
        }
    }

    fn sample_decision(num: u32, status: DecisionStatus) -> Decision {
        Decision {
            id: DecisionId(format!("dec_{num}")),
            project_id: ProjectId("prj_test".into()),
            num,
            question_id: None,
            task_id: None,
            epic_id: None,
            title: format!("Decision {num} choice"),
            body: "HTTP-only architecture for TUI".into(),
            alternatives: vec!["Direct SQLite".into(), "Web-only".into()],
            status,
            superseded_by_decision_id: None,
            decided_by: Some(PrincipalId("prn_worker1".into())),
            version: 1,
            created_at_ms: 1_700_000_000_000,
            updated_at_ms: 1_700_000_000_000,
        }
    }

    fn sample_agent() -> AgentRosterWire {
        AgentRosterWire {
            agent: ProjectAgent {
                project_id: ProjectId("prj_test".into()),
                principal_id: PrincipalId("prn_worker1".into()),
                handle: "maya/agy-owl".into(),
                display_name: "Agy Owl".into(),
                owner_principal_id: None,
                tool: Some("agy".into()),
                role_profile: AgentRoleProfile::Worker,
                is_coordinator: false,
                pool_mode: PoolMode::OwnerPool,
                max_concurrent_tasks: 1,
                min_quota_pct: None,
                capabilities: vec![],
                delivery_mode: DeliveryMode::Push,
                session_id: None,
                worktree_path: None,
                active: true,
                joined_at_ms: 1_700_000_000_000,
                left_at_ms: None,
            },
            telemetry: Some(AgentTelemetry {
                principal_id: PrincipalId("prn_worker1".into()),
                project_id: ProjectId("prj_test".into()),
                presence_state: PresenceState::Active,
                delivery_mode: DeliveryMode::Push,
                short_term_pct: Some(80),
                short_term_resets_at_ms: None,
                long_term_pct: Some(90),
                long_term_resets_at_ms: None,
                quota_state: QuotaState::Ok,
                current_task_id: Some(TaskId("tsk_119".into())),
                approval_summary: None,
                approval_since_ms: None,
                approval_source: None,
                last_heartbeat_at_ms: 1_700_000_090_000,
                updated_at_ms: 1_700_000_090_000,
            }),
        }
    }

    fn sample_event(seq: i64, kind: &str, payload: serde_json::Value) -> EventEnvelope {
        EventEnvelope {
            id: EventId(format!("evt_{seq}")),
            project_id: ProjectId("prj_test".into()),
            seq,
            kind: kind.into(),
            entity_kind: Some("task".into()),
            entity_id: Some("tsk_119".into()),
            actor_principal_id: PrincipalId("prn_worker1".into()),
            owner_principal_id: None,
            credential_id: None,
            origin_connector_id: None,
            payload,
            created_at_ms: 1_700_000_080_000,
        }
    }

    fn sample_snapshot(paused: bool) -> TuiSnapshot {
        TuiSnapshot {
            project: sample_project(paused),
            tasks: vec![
                sample_task(119, TaskStatus::InProgress, 1, 60, "Build estado tui"),
                sample_task(120, TaskStatus::Stalled, 0, 20, "Fix flaky CI"),
                sample_task(121, TaskStatus::Defined, 2, 0, "Write docs"),
                sample_task(100, TaskStatus::Done, 1, 100, "Bootstrap core"),
                sample_task(101, TaskStatus::Cancelled, 3, 0, "Obsolete task"),
            ],
            questions: vec![
                sample_question(1, true, QuestionState::Open),
                sample_question(2, false, QuestionState::Answered),
            ],
            decisions: vec![
                sample_decision(1, DecisionStatus::Accepted),
                sample_decision(2, DecisionStatus::Proposed),
            ],
            agents: vec![sample_agent()],
            events: vec![
                sample_event(
                    10,
                    "task.progress",
                    json!({ "code": "119", "pct": 60, "msg": "Wired 4-pane grid" }),
                ),
                sample_event(
                    9,
                    "decision.recorded",
                    json!({ "num": 2, "title": "HTTP-only TUI" }),
                ),
            ],
            fetched_at_ms: 1_700_000_095_000,
        }
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn render_to_string(app: &mut TuiApp, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("test terminal");
        terminal.draw(|f| app.render(f)).expect("draw frame");
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn pane_cycling_tab_and_backtab() {
        let mut app = TuiApp::new("Estado", "estado", "http://127.0.0.1:7421", false);
        assert_eq!(app.active_pane, Pane::Tasks);

        app.handle_key(press(KeyCode::Tab));
        assert_eq!(app.active_pane, Pane::Questions);
        app.handle_key(press(KeyCode::Tab));
        assert_eq!(app.active_pane, Pane::Decisions);
        app.handle_key(press(KeyCode::Tab));
        assert_eq!(app.active_pane, Pane::Activity);
        app.handle_key(press(KeyCode::Tab));
        assert_eq!(app.active_pane, Pane::Tasks);

        app.handle_key(press(KeyCode::BackTab));
        assert_eq!(app.active_pane, Pane::Activity);
        app.handle_key(press(KeyCode::BackTab));
        assert_eq!(app.active_pane, Pane::Decisions);
        app.handle_key(press(KeyCode::BackTab));
        assert_eq!(app.active_pane, Pane::Questions);
        app.handle_key(press(KeyCode::BackTab));
        assert_eq!(app.active_pane, Pane::Tasks);
    }

    #[test]
    fn list_scrolling_respects_bounds() {
        let mut app = TuiApp::new("Estado", "estado", "http://127.0.0.1:7421", false);
        app.apply_snapshot(sample_snapshot(false));
        // 3 open tasks (119, 120, 121)
        assert_eq!(app.visible_tasks().len(), 3);
        assert_eq!(app.tasks_state.selected(), Some(0));

        // Scrolling up at 0 stays at 0
        app.handle_key(press(KeyCode::Char('k')));
        assert_eq!(app.tasks_state.selected(), Some(0));

        // Scroll down through items and clamp at len - 1
        app.handle_key(press(KeyCode::Char('j')));
        assert_eq!(app.tasks_state.selected(), Some(1));
        app.handle_key(press(KeyCode::Char('j')));
        assert_eq!(app.tasks_state.selected(), Some(2));
        app.handle_key(press(KeyCode::Char('j')));
        assert_eq!(app.tasks_state.selected(), Some(2));

        // Jump first / last
        app.handle_key(press(KeyCode::Char('g')));
        assert_eq!(app.tasks_state.selected(), Some(0));
        app.handle_key(press(KeyCode::Char('G')));
        assert_eq!(app.tasks_state.selected(), Some(2));
    }

    #[test]
    fn show_all_toggle_filters_terminal_tasks() {
        let mut app = TuiApp::new("Estado", "estado", "http://127.0.0.1:7421", false);
        app.apply_snapshot(sample_snapshot(false));

        assert!(!app.show_all);
        let open_codes: Vec<&str> = app
            .visible_tasks()
            .iter()
            .map(|t| t.code.as_str())
            .collect();
        assert_eq!(open_codes, vec!["119", "120", "121"]);

        app.handle_key(press(KeyCode::Char('a')));
        assert!(app.show_all);
        let all_codes: Vec<&str> = app
            .visible_tasks()
            .iter()
            .map(|t| t.code.as_str())
            .collect();
        assert_eq!(all_codes, vec!["119", "120", "121", "100", "101"]);

        // Move selection to last item (index 4), then toggle back to open-only -> clamps cleanly
        app.select_last();
        assert_eq!(app.tasks_state.selected(), Some(4));
        app.handle_key(press(KeyCode::Char('a')));
        assert!(!app.show_all);
        assert_eq!(app.tasks_state.selected(), Some(2));
    }

    #[test]
    fn event_summary_and_relative_time_formatting() {
        let ev1 = sample_event(
            1,
            "task.progress",
            json!({ "code": "119", "pct": 75, "msg": "Added\nnewline   support" }),
        );
        assert_eq!(format_event_summary(&ev1), "119 75% Added newline support");

        let mut ev2 = sample_event(
            2,
            "question.asked",
            json!({ "num": 7, "title": "Use SSE?" }),
        );
        ev2.entity_kind = Some("question".into());
        assert_eq!(format_event_summary(&ev2), "Q7 Use SSE?");

        assert_eq!(format_relative_time(100_000, 98_000), "now");
        assert_eq!(format_relative_time(100_000, 70_000), "30s");
        assert_eq!(format_relative_time(400_000, 100_000), "5m");
        assert_eq!(format_relative_time(7_300_000, 100_000), "2h");
        assert_eq!(format_relative_time(200_000_000, 1_000_000), "2d");
    }

    #[test]
    fn render_four_panes_and_detail_overlay_in_test_backend() {
        let mut app = TuiApp::new("Estado v2", "estado", "http://127.0.0.1:7421", false);
        app.now_ms_override = Some(1_700_000_100_000);
        app.apply_snapshot(sample_snapshot(true));

        let screen = render_to_string(&mut app, 120, 36);
        assert!(!screen.trim().is_empty());
        assert!(screen.contains("Estado v2"));
        assert!(screen.contains("PAUSED"));
        assert!(screen.contains("@maya/agy-owl"));
        assert!(screen.contains("1. Tasks (3/5) [open]"));
        assert!(screen.contains("2. Open Questions (1)"));
        assert!(screen.contains("3. Decisions (2)"));
        assert!(screen.contains("4. Recent Activity (2)"));
        assert!(screen.contains("Build estado tui"));
        assert!(screen.contains("[BLOCKING]"));
        assert!(screen.contains("Decision 2 choice"));
        assert!(screen.contains("task.progress"));

        // Press Enter to open task detail overlay
        app.handle_key(press(KeyCode::Enter));
        assert!(app.detail.is_some());
        let overlay_screen = render_to_string(&mut app, 120, 36);
        assert!(overlay_screen.contains("Task 119"));
        assert!(overlay_screen.contains("Detailed description for task 119"));
        assert!(overlay_screen.contains("Implementing TUI panes"));

        // Dismiss with Esc
        app.handle_key(press(KeyCode::Esc));
        assert!(app.detail.is_none());

        // Dismiss with Left and Enter also work
        app.handle_key(press(KeyCode::Enter));
        assert!(app.detail.is_some());
        app.handle_key(press(KeyCode::Left));
        assert!(app.detail.is_none());

        // Question, Decision, and Activity detail overlays
        app.handle_key(press(KeyCode::Tab));
        app.handle_key(press(KeyCode::Enter));
        let q_overlay = render_to_string(&mut app, 120, 36);
        assert!(q_overlay.contains("Question Q1"));
        assert!(q_overlay.contains("Need architectural alignment"));
        app.handle_key(press(KeyCode::Enter));
        assert!(app.detail.is_none());

        app.handle_key(press(KeyCode::Tab));
        app.handle_key(press(KeyCode::Enter));
        let d_overlay = render_to_string(&mut app, 120, 36);
        assert!(d_overlay.contains("Decision D2"));
        assert!(d_overlay.contains("Direct SQLite"));
        app.handle_key(press(KeyCode::Esc));

        app.handle_key(press(KeyCode::Tab));
        app.handle_key(press(KeyCode::Enter));
        let e_overlay = render_to_string(&mut app, 120, 36);
        assert!(e_overlay.contains("Event #10"));
        assert!(e_overlay.contains("Wired 4-pane grid"));
        app.handle_key(press(KeyCode::Esc));

        // Connection error banner renders without crashing
        app.apply_error("connection refused (server restarting)".into());
        let err_screen = render_to_string(&mut app, 120, 36);
        assert!(err_screen.contains("CONNECTION ERROR"));
        assert!(err_screen.contains("connection refused"));
    }
}
