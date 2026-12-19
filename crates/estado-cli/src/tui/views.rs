//! Mission Control 7-view ratatui renderers (`#138`).
//!
//! Renders the header bar (server badge, project title, `PAUSED`, live SSE indicator, RAM-only
//! human session badge, `[Ctrl+K]` / `[?]` buttons), an optional error/status banner, the
//! collapsible left sidebar (server switcher, projects with done/total & Q# badges, 7 view tabs
//! with live badges) and the active main view:
//! 1. Overview (Milestone/Epic progress bars, ETA band, next deliverable, critical path)
//! 2. Board + split Task Inspector (Details / Context Capsule / inline Chat)
//! 3. Calm Inbox (Blocking questions & mentions / Ready & FYI / Background)
//! 4. Rooms & Threads (unread badges, per-participant colors, bot icons, subscribers)
//! 5. Decisions (rationale, alternatives, inline discussion)
//! 6. Timeline (activity feed + event payload detail)
//! 7. Party (presence, roles, quota bars, awaiting-approval callouts)
//!
//! Every interactive element registers a [`ClickTarget`] region on `app.click_regions` so that
//! `TuiApp::hit_test` can dispatch mouse clicks. Lists are always one terminal row per item so
//! that row hit-testing maps 1:1 to list indices (using the `ListState` offset after render).

use super::state::{
    ActiveView, AgentRosterWire, BoardInspectorTab, BoardRow, BoardSort, BorderScrollbar, ChatMark,
    ClickTarget, ENTITY_THREADS_VIRTUAL_ID, FocusZone, InboxTierTab, InlineReplyTarget,
    MentionPopup, SseStatus, TuiApp, TuiSnapshot, collapse_whitespace, format_duration_ms,
    format_event_summary, format_relative_time, is_mention_item,
};
use super::{charts, theme};
use estado_core::domain::{
    Decision, DecisionStatus, EventEnvelope, Message, Question, QuestionState, SubscriptionState,
    Task, TaskStatus, TestStatus, Thread, ThreadStatus,
};
use estado_core::identity::{AgentTelemetry, InboxItem, PresenceState, QuotaState};
use estado_core::ids::TaskId;
use estado_core::metrics::EtaBand;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Wrap,
};
use std::collections::HashMap;

const SIDEBAR_WIDTH: u16 = 28;
const STATUS_BANNER_TTL_MS: i64 = 6_000;
const WIDE_SPLIT_MIN_WIDTH: u16 = 90;
const ROOMS_THREE_COL_MIN_WIDTH: u16 = 100;
const BAR_WIDTH: usize = 12;

/// High-contrast participant palette (no sky/cyan neighbours, see #114).
const PARTICIPANT_COLORS: [Color; 8] = [
    Color::LightGreen,
    Color::LightMagenta,
    Color::Yellow,
    Color::LightBlue,
    Color::LightRed,
    Color::Green,
    Color::Magenta,
    Color::LightCyan,
];

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Render the full Mission Control frame (header, banner, sidebar, active view, footer).
///
/// Also keeps focus on drawn panes (#159): the terminal size decides whether the sidebar is drawn,
/// and a focused reply box that had no room to render this frame gives its focus back.
pub fn render(frame: &mut Frame<'_>, app: &mut TuiApp) {
    let area = frame.area();
    app.set_viewport(area.width, area.height);
    app.inline_dock_drawn = false;
    app.scrollbars.clear();
    app.chat_newer = 0;
    app.chat_bottom_msg = None;
    render_frame(frame, app, area);
    draw_scrollbars(frame, app);
    if app.inline_composer.focused && !app.inline_dock_drawn {
        app.inline_composer.focused = false;
    }
}

fn render_frame(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    if area.width < 24 || area.height < 6 {
        frame.render_widget(
            Paragraph::new("estado tui: enlarge terminal").style(theme::muted()),
            area,
        );
        return;
    }

    // Without the sidebar the views stay one click / key away on a one-line bar (#161). Toasts
    // live on the footer's status line, so they never move the panes when they come and go.
    let view_bar = !app.sidebar_visible();
    let mut constraints = vec![Constraint::Length(1)];
    if view_bar {
        constraints.push(Constraint::Length(1));
    }
    constraints.push(Constraint::Min(3));
    constraints.push(Constraint::Length(1));
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints(constraints)
        .split(area);
    let mut rows = rows.iter().copied();
    let mut next_row = || rows.next().unwrap_or_default();

    render_header(frame, app, next_row());
    if view_bar {
        render_view_bar(frame, app, next_row());
    }
    let body = next_row();
    let footer = next_row();

    // The sidebar's divider doubles as the main view's left wall (#167).
    let (main, sidebar_wall) = if app.sidebar_visible() {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(SIDEBAR_WIDTH), Constraint::Min(40)])
            .split(body);
        render_sidebar(frame, app, cols[0]);
        let main = share_wall(cols[1]);
        (main, Some(capture_wall(frame, main, true)))
    } else {
        (body, None)
    };

    if app.snapshot.is_none() {
        render_loading(frame, app, main);
    } else {
        match app.active_view {
            ActiveView::Overview => render_overview(frame, app, main),
            ActiveView::Board => render_board(frame, app, main),
            ActiveView::Inbox => render_inbox(frame, app, main),
            ActiveView::Rooms => render_rooms(frame, app, main),
            ActiveView::Decisions => render_decisions(frame, app, main),
            ActiveView::Timeline => render_timeline(frame, app, main),
            ActiveView::Party => render_party(frame, app, main),
            ActiveView::Artifacts => render_artifacts(frame, app, main),
        }
    }
    if let Some(wall) = sidebar_wall {
        // Accent while the sidebar has focus; otherwise each main pane keeps its own colour.
        let style = (app.focus == FocusZone::SidebarProjects).then(|| theme::border(true));
        wall.join(frame.buffer_mut(), style);
    }

    render_footer(frame, app, footer);
}

// ---------------------------------------------------------------------------
// Shared walls (#167): side-by-side panes draw one divider, not `││`
// ---------------------------------------------------------------------------

/// `right` moved one column left so its left border lands on its neighbour's right border.
fn share_wall(right: Rect) -> Rect {
    if right.x == 0 {
        return right;
    }
    Rect {
        x: right.x - 1,
        width: right.width + 1,
        ..right
    }
}

/// `below` moved one row up so its top border lands on the bottom border of the pane above.
fn share_row(below: Rect) -> Rect {
    if below.y == 0 {
        return below;
    }
    Rect {
        y: below.y - 1,
        height: below.height + 1,
        ..below
    }
}

/// Remember the wall the pane at `second` is about to draw its border over: its left column
/// when it sits beside its neighbour, its top row when it sits below it.
fn capture_wall(frame: &mut Frame<'_>, second: Rect, side_by_side: bool) -> theme::SharedWall {
    let buf = frame.buffer_mut();
    if side_by_side {
        theme::SharedWall::column(buf, second.x, second.y, second.height)
    } else {
        theme::SharedWall::row(buf, second.x, second.y, second.width)
    }
}

/// Merge a captured wall with what the second pane drew; accent when either side has focus.
fn join_wall(frame: &mut Frame<'_>, wall: theme::SharedWall, focused: bool) {
    wall.join(frame.buffer_mut(), Some(theme::border(focused)));
}

// ---------------------------------------------------------------------------
// Clickable inline segments
// ---------------------------------------------------------------------------

type Seg = (Span<'static>, Option<ClickTarget>);

fn seg(span: Span<'static>) -> Seg {
    (span, None)
}

fn seg_click(span: Span<'static>, target: ClickTarget) -> Seg {
    (span, Some(target))
}

fn segs_width(segs: &[Seg]) -> u16 {
    let w: usize = segs.iter().map(|(s, _)| s.width()).sum();
    u16::try_from(w).unwrap_or(u16::MAX)
}

/// Render a single row of segments starting at `area.x`, registering click regions for
/// clickable segments (clipped to `area`). Returns the width consumed.
fn render_segments(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect, segs: Vec<Seg>) -> u16 {
    if area.width == 0 || area.height == 0 {
        return 0;
    }
    let right = area.x.saturating_add(area.width);
    let mut x = area.x;
    let mut spans = Vec::with_capacity(segs.len());
    let mut clicks = Vec::new();
    for (span, target) in segs {
        let w = u16::try_from(span.width()).unwrap_or(u16::MAX);
        if let Some(t) = target
            && x < right
        {
            clicks.push((Rect::new(x, area.y, w.min(right - x), 1), t));
        }
        x = x.saturating_add(w);
        spans.push(span);
    }
    frame.render_widget(
        Paragraph::new(Line::from(spans)),
        Rect::new(area.x, area.y, area.width, 1),
    );
    for (r, t) in clicks {
        app.register_click(r, t);
    }
    x.saturating_sub(area.x).min(area.width)
}

fn row_rect(inner: Rect, offset: u16) -> Rect {
    Rect::new(inner.x, inner.y.saturating_add(offset), inner.width, 1)
}

/// Register one click region per visible row of a one-line-per-item list rendered in `inner`.
fn register_list_rows(
    app: &mut TuiApp,
    inner: Rect,
    offset: usize,
    len: usize,
    is_clickable: impl Fn(usize) -> bool,
    target: impl Fn(usize) -> ClickTarget,
) {
    for row in 0..inner.height {
        let idx = offset + row as usize;
        if idx >= len {
            break;
        }
        if is_clickable(idx) {
            app.register_click(row_rect(inner, row), target(idx));
        }
    }
}

// ---------------------------------------------------------------------------
// Scrollbars, `idx/total` counters and the newer-messages pill (#161)
// ---------------------------------------------------------------------------

/// Queue a thumb-only scrollbar on border column `x` beside `rows`, showing `offset` (the first
/// visible row) out of `total`. Nothing when everything fits.
fn defer_scrollbar(
    app: &mut TuiApp,
    x: u16,
    rows: Rect,
    total: usize,
    offset: usize,
    focused: bool,
) {
    let viewport = usize::from(rows.height);
    if viewport == 0 || total <= viewport {
        return;
    }
    app.scrollbars.push(BorderScrollbar {
        track: Rect::new(x, rows.y, 1, rows.height),
        total,
        viewport,
        offset,
        focused,
    });
}

/// Draw the queued scrollbars over the finished panes.
fn draw_scrollbars(frame: &mut Frame<'_>, app: &mut TuiApp) {
    for sb in std::mem::take(&mut app.scrollbars) {
        draw_border_scrollbar(frame, sb);
    }
}

/// Draw one scrollbar over a border: only the thumb, so the border shows through as the track.
pub(crate) fn draw_border_scrollbar(frame: &mut Frame<'_>, sb: BorderScrollbar) {
    if sb.total <= sb.viewport || sb.track.height == 0 {
        return;
    }
    let max = sb.total - sb.viewport;
    let mut state = ScrollbarState::new(max + 1)
        .position(sb.offset.min(max))
        .viewport_content_length(sb.viewport);
    let style = if sb.focused {
        theme::border(true).add_modifier(Modifier::BOLD)
    } else {
        theme::text()
    };
    let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(None)
        .thumb_symbol("┃")
        .thumb_style(style);
    frame.render_stateful_widget(bar, sb.track, &mut state);
}

/// The selected row's 1-based position among `len` rows, for the `idx/total` counter.
fn list_pos(selected: Option<usize>, len: usize) -> Option<(usize, usize)> {
    (len > 0).then(|| (selected.unwrap_or(0).min(len - 1) + 1, len))
}

/// `block` with key hints and the `idx/total` counter in its bottom border.
fn with_list_footer(
    block: Block<'static>,
    hints: &[(&str, &str)],
    pos: Option<(usize, usize)>,
    focused: bool,
) -> Block<'static> {
    match theme::list_footer(hints, pos, focused) {
        Some(line) => block.title_bottom(line),
        None => block,
    }
}

/// A list pane's frame: `meta` in the top border, the `idx/total` counter in the bottom one.
/// Stacked above its detail pane the bottom border is that pane's titled top, so the counter
/// joins the top metadata instead (#161).
fn list_block(
    title: String,
    meta: String,
    pos: Option<(usize, usize)>,
    focused: bool,
    width: u16,
    bottom_visible: bool,
) -> Block<'static> {
    if bottom_visible {
        let block = theme::panel_with_meta(title, meta, focused, width);
        return with_list_footer(block, &[], pos, focused);
    }
    let meta = match pos {
        Some((i, n)) => format!(" {i}/{n} ·{meta}"),
        None => meta,
    };
    theme::panel_with_meta(title, meta, focused, width)
}

/// Track the open chat between frames: while the user is scrolled up, messages that arrive push
/// in below what they are reading instead of moving it, and are counted as "newer". Returns that
/// count (0 at the bottom).
fn track_chat(app: &mut TuiApp, key: &str, msgs: usize, lines: usize) -> usize {
    let mark = app.chat_mark.get_or_insert_with(ChatMark::default);
    if mark.key != key {
        *mark = ChatMark {
            key: key.to_string(),
            seen: msgs,
            msgs,
            lines,
        };
        return 0;
    }
    if app.inspector_scroll == 0 {
        mark.seen = msgs;
    } else if msgs > mark.msgs {
        let grown = u16::try_from(lines.saturating_sub(mark.lines)).unwrap_or(u16::MAX);
        app.inspector_scroll = app.inspector_scroll.saturating_add(grown);
    }
    mark.msgs = msgs;
    mark.lines = lines;
    if app.inspector_scroll > 0 {
        msgs.saturating_sub(mark.seen)
    } else {
        0
    }
}

/// Draw a bottom-anchored chat body (Rooms messages, Board chat): `pane` is the pane holding it
/// (its right border carries the scrollbar), `chat` is `(key, message count)` once the messages
/// are loaded and `starts` the first line of each message. A scrolled-up chat with newer
/// messages gets a clickable `↓ N newer · G` pill.
fn render_chat_body(
    frame: &mut Frame<'_>,
    app: &mut TuiApp,
    pane: Rect,
    area: Rect,
    chat: Option<(&str, usize)>,
    (lines, starts): (Vec<Line<'static>>, Vec<usize>),
) {
    let total = lines.len();
    let newer = chat.map_or(0, |(key, msgs)| track_chat(app, key, msgs, total));
    let scroll = clamp_bottom_scroll(app, total, area.height);
    if chat.is_some() {
        let bottom = usize::from(scroll) + usize::from(area.height.saturating_sub(1));
        app.chat_bottom_msg = starts.iter().rposition(|&start| start <= bottom);
    }
    frame.render_widget(Paragraph::new(lines).scroll((scroll, 0)), area);
    let focused = app.focus == FocusZone::MainSecondary;
    defer_scrollbar(
        app,
        pane.right().saturating_sub(1),
        area,
        total,
        usize::from(scroll),
        focused,
    );
    if newer == 0 || app.inspector_scroll == 0 || area.height == 0 {
        return;
    }
    let label = format!(" ↓ {newer} newer · G ");
    let w = u16::try_from(Span::raw(&label).width()).unwrap_or(u16::MAX);
    if w + 2 > area.width {
        return;
    }
    let pill = Rect::new(area.right() - w - 1, area.bottom() - 1, w, 1);
    frame.render_widget(
        Paragraph::new(Span::styled(label, theme::badge(theme::palette().accent))),
        pill,
    );
    app.register_click(pill, ClickTarget::JumpToNewest);
    app.chat_newer = newer;
}

/// Draw a top-anchored, word-wrapped detail body clamped to its content (#148), with a
/// scrollbar on `pane`'s right border when it overflows.
fn render_detail_body(
    frame: &mut Frame<'_>,
    app: &mut TuiApp,
    pane: Rect,
    area: Rect,
    lines: Vec<Line<'static>>,
    focused: bool,
) {
    let total = wrapped_rows(&lines, area.width);
    let scroll = clamp_top_scroll(app, &lines, area);
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        area,
    );
    defer_scrollbar(
        app,
        pane.right().saturating_sub(1),
        area,
        total,
        usize::from(scroll),
        focused,
    );
}

// ---------------------------------------------------------------------------
// Header, banner, footer
// ---------------------------------------------------------------------------

fn render_header(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    let server_name = app
        .active_server()
        .map_or_else(|| "no server".to_string(), |s| s.name.clone());
    let paused = app.snapshot.as_ref().is_some_and(|s| s.project.paused);
    // Not live: say how old the data on screen is (#160).
    let data_age_ms = app
        .snapshot
        .as_ref()
        .map(|s| app.now_ms() - s.fetched_at_ms);
    let (mut sse_label, sse_color) = SseStatus::header_label(&app.sse_status, data_age_ms);
    // Still trying: the ◌ spins (#161).
    if matches!(
        app.sse_status,
        SseStatus::Connecting | SseStatus::Reconnecting(_)
    ) {
        sse_label = sse_label.replacen('◌', charts::spinner(app.now_ms()), 1);
    }

    let mut left = vec![
        seg_click(
            Span::styled(format!(" ⇄ {server_name} "), theme::badge(Color::Blue)),
            ClickTarget::OpenServerSwitcher,
        ),
        seg(Span::raw(" ")),
        seg(Span::styled(
            app.project_title(),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
        seg(Span::raw(" ")),
    ];
    if paused {
        left.push(seg(Span::styled(" PAUSED ", theme::danger_badge())));
        left.push(seg(Span::raw(" ")));
    }
    left.push(seg(Span::styled(
        sse_label,
        Style::default().fg(sse_color).add_modifier(Modifier::BOLD),
    )));
    left.push(seg(Span::styled(
        format!("  › {}", app.active_view.label()),
        theme::secondary(),
    )));

    let mut right = Vec::new();
    match app.active_human_handle() {
        Some(h) => right.push(seg(Span::styled(
            format!(" 👤 @{h} "),
            theme::badge(Color::Green),
        ))),
        None => right.push(seg_click(
            Span::styled(" [L] Human Login ", Style::default().fg(Color::Yellow)),
            ClickTarget::TriggerHumanLogin,
        )),
    }
    right.push(seg(Span::raw(" ")));
    right.push(seg_click(
        Span::styled(" [Ctrl+K] Jump ", theme::key()),
        ClickTarget::OpenQuickJump,
    ));
    right.push(seg(Span::raw(" ")));
    right.push(seg_click(
        Span::styled(" [?] Help ", theme::key()),
        ClickTarget::OpenHelp,
    ));

    // Active colour preset (#165), shown only when it fits beside everything else.
    let theme_segs = vec![
        seg(Span::styled(" T ", theme::key())),
        seg(Span::styled(
            format!("{} ", app.theme.name()),
            theme::muted(),
        )),
    ];
    let left_w = segs_width(&left);
    if left_w + segs_width(&right) + segs_width(&theme_segs) < area.width {
        right.splice(0..0, theme_segs);
    }
    let right_w = segs_width(&right);
    if left_w.saturating_add(right_w).saturating_add(1) <= area.width {
        render_segments(frame, app, area, left);
        let rx = area.x + area.width - right_w;
        render_segments(frame, app, Rect::new(rx, area.y, right_w, 1), right);
    } else if right_w < area.width {
        // Narrow terminal: keep the action buttons visible, clip the title side.
        let left_area = Rect::new(area.x, area.y, area.width - right_w, 1);
        render_segments(frame, app, left_area, left);
        let rx = area.x + area.width - right_w;
        render_segments(frame, app, Rect::new(rx, area.y, right_w, 1), right);
    } else {
        render_segments(frame, app, area, left);
    }
}

/// Live count beside a view's name on the compact view bar: blocking questions (or mentions)
/// on Needs You, unread messages on Rooms, agents awaiting approval on Party (#161).
fn view_bar_badge(app: &TuiApp, v: ActiveView) -> Option<(String, Style)> {
    let badge = |count: usize, marker: &str, color: Color| {
        (count > 0).then(|| (format!("{marker}{count}"), theme::bold(color)))
    };
    match v {
        ActiveView::Inbox => badge(app.blocking_badge_count(), "•", theme::palette().danger)
            .or_else(|| badge(app.mention_count(), "@", Color::LightCyan)),
        ActiveView::Rooms => badge(
            app.snapshot.as_ref().map_or(0, total_unread),
            "•",
            Color::LightBlue,
        ),
        ActiveView::Party => badge(app.awaiting_approval_count(), "!", Color::Yellow),
        ActiveView::Artifacts => badge(app.in_review_artifact_count(), "•", Color::Yellow),
        _ => None,
    }
}

/// One-line view tabs shown while the sidebar is collapsed (#161):
/// `☰  1 Overview  2 Board  3 Needs You•1  4 Rooms•2 …`. Every tab is clickable and `☰` brings
/// the sidebar back. When the names don't fit, only the active view keeps its name.
fn render_view_bar(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    let tabs = |named: fn(ActiveView) -> bool, gap: &'static str| -> Vec<Seg> {
        let mut segs = vec![seg_click(
            Span::styled(" ☰ ", theme::key()),
            ClickTarget::ToggleSidebar,
        )];
        for v in ActiveView::ALL {
            let active = v == app.active_view;
            let pill = theme::badge(theme::palette().accent);
            let name = if active || named(v) {
                format!("{} {}", v.key_num(), v.label())
            } else {
                v.key_num().to_string()
            };
            segs.push(seg(Span::raw(gap)));
            let (text, badge) = match view_bar_badge(app, v) {
                Some((b, style)) => (name, Some((b, if active { pill } else { style }))),
                None => (name, None),
            };
            let mut spans = vec![Span::styled(
                if active { format!(" {text}") } else { text },
                if active { pill } else { theme::secondary() },
            )];
            if let Some((b, style)) = badge {
                spans.push(Span::styled(b, style));
            }
            if active {
                spans.push(Span::styled(" ", pill));
            }
            for span in spans {
                segs.push(seg_click(span, ClickTarget::SelectView(v)));
            }
        }
        segs
    };
    let mut segs = tabs(|_| true, "  ");
    if segs_width(&segs) > area.width {
        segs = tabs(|_| true, " ");
    }
    if segs_width(&segs) > area.width {
        segs = tabs(|_| false, " ");
    }
    let hint = vec![
        seg(Span::styled("b", theme::key())),
        seg(Span::styled(" sidebar ", theme::muted())),
    ];
    let used = render_segments(frame, app, area, segs);
    let hint_w = segs_width(&hint);
    if used + hint_w + 2 <= area.width {
        let x = area.x + area.width - hint_w;
        render_segments(frame, app, Rect::new(x, area.y, hint_w, 1), hint);
    }
}

/// The toast for the status line, most urgent first: the last error, a recent status message,
/// then the pause notice. `(text, style)`.
fn toast(app: &TuiApp) -> Option<(String, Style)> {
    if let Some(err) = &app.last_error {
        return Some((
            format!(" ⚠ {} ", collapse_whitespace(err)),
            theme::danger_badge(),
        ));
    }
    if let Some((msg, ts)) = &app.status_banner
        && app.now_ms().saturating_sub(*ts) < STATUS_BANNER_TTL_MS
    {
        return Some((
            format!(" ✓ {} ", collapse_whitespace(msg)),
            theme::badge(Color::Green),
        ));
    }
    if let Some(snap) = &app.snapshot
        && snap.project.paused
    {
        let reason = snap
            .project
            .paused_reason
            .as_deref()
            .filter(|r| !r.trim().is_empty())
            .unwrap_or("dispatches, patrols & runners are halted");
        return Some((
            format!(
                " ⏸ Project paused: {} (P to unpause) ",
                collapse_whitespace(reason)
            ),
            theme::badge(Color::Yellow),
        ));
    }
    None
}

fn footer_hints(app: &TuiApp) -> Vec<(&'static str, &'static str)> {
    if app.focus == FocusZone::SidebarProjects && app.sidebar_open {
        return vec![
            ("j/k", "project"),
            ("Enter", "switch"),
            ("→/Esc", "back to view"),
            ("S", "server"),
            ("b", "hide sidebar"),
            ("?", "help"),
            ("q", "quit"),
        ];
    }
    if app.mention_popup().is_some() {
        return vec![
            ("↑/↓", "choose"),
            ("Tab/Enter", "complete"),
            ("Esc", "close list"),
        ];
    }
    if app.inline_composer.focused {
        // #158: Ctrl+E is end-of-line now; Ctrl+O toggles, Alt+Enter / Ctrl+J add a line.
        return if app.inline_composer.multiline {
            vec![
                ("Ctrl+S", "send"),
                ("Enter", "newline"),
                ("Ctrl+O", "1-line"),
                ("Ctrl+A/E", "line start/end"),
                ("PgUp/Dn", "scroll"),
                ("Esc", "close"),
            ]
        } else {
            vec![
                ("Enter", "send"),
                ("Alt+Enter", "newline"),
                ("Ctrl+O", "multiline"),
                ("Ctrl+A/E", "line start/end"),
                ("PgUp/Dn", "scroll"),
                ("Esc", "close"),
            ]
        };
    }
    if app.active_view == ActiveView::Rooms {
        // Rooms is a chat app driven by arrows, Enter and Esc (#159, #164).
        let archive = if app.focus == FocusZone::RoomsList {
            ("X", "archive room")
        } else {
            ("X", "delete thread")
        };
        return vec![
            ("←/→", "columns"),
            ("↑/↓", "move"),
            ("Enter", "open"),
            ("Esc", "back"),
            ("n", "new thread"),
            ("N", "new room"),
            ("c", "reply"),
            ("m", "mute"),
            archive,
            ("Tab", "column"),
            ("1-8", "views"),
            ("Ctrl+K", "jump"),
            ("?", "help"),
            ("q", "quit"),
        ];
    }
    let inspector = app.active_view.has_inspector();
    let detail_focused = inspector && app.focus == FocusZone::MainSecondary;
    let mut hints: Vec<(&'static str, &'static str)> = if detail_focused {
        vec![
            ("←/Esc", "back to list"),
            ("j/k", "scroll"),
            ("g/G", "start/end"),
        ]
    } else if app.active_view == ActiveView::Overview {
        Vec::new()
    } else {
        let mut nav = vec![("j/k", "select")];
        if inspector {
            nav.push(("→/Enter", "details"));
        }
        nav
    };
    hints.extend(match app.active_view {
        ActiveView::Overview => vec![("j/k", "scroll"), ("P", "pause"), ("r", "refresh")],
        ActiveView::Board => vec![
            ("Tab", "inspector tab"),
            ("s", "start"),
            ("d", "done"),
            ("x", "stall"),
            ("X", "cancel"),
            ("c", "chat"),
            ("n", "new"),
            ("e", "edit"),
            ("f", "filter"),
            ("o", "sort"),
            ("A", "all/open"),
        ],
        ActiveView::Inbox if app.inbox_tier == InboxTierTab::Blocking => vec![
            ("Tab", "category"),
            ("a", "answer"),
            ("y", "accept pick"),
            ("R", "retire"),
            ("c", "discuss"),
            ("V", "approvals"),
            ("A", "all/open"),
        ],
        ActiveView::Inbox => vec![
            ("Tab", "category"),
            ("y", "ack"),
            ("C", "ack all"),
            ("o", "open thread"),
            ("c", "reply"),
            ("V", "approvals"),
        ],
        ActiveView::Rooms => Vec::new(),
        ActiveView::Decisions => vec![
            ("n", "record"),
            ("s", "supersede"),
            ("c", "discuss"),
            ("A", "all/active"),
        ],
        ActiveView::Timeline => vec![("r", "refresh")],
        ActiveView::Party => vec![
            ("o", "open task"),
            ("c", "message"),
            ("X", "remove"),
            ("L", "human login"),
            ("P", "pause"),
        ],
        ActiveView::Artifacts => vec![
            ("y", "approve"),
            ("R", "changes"),
            ("f", "kind"),
            ("c", "discuss"),
            ("A", "all/active"),
        ],
    });
    hints.push(("1-8", "views"));
    if app.sidebar_visible() {
        hints.push(("←", "projects"));
    }
    hints.extend([("Ctrl+K", "jump"), ("?", "help"), ("q", "quit")]);
    hints
}

/// The status line: a toast (error, status, pause notice) when there is one, then the key
/// hints for the focused pane in whatever room is left (#161: toasts never shift the layout).
fn render_footer(frame: &mut Frame<'_>, app: &TuiApp, area: Rect) {
    let mut spans = Vec::new();
    if let Some((text, style)) = toast(app) {
        let max = (usize::from(area.width) * 2 / 3).max(24);
        let text = if str_width(&text) > max {
            format!("{} ", truncate(text.trim_end(), max.saturating_sub(1)))
        } else {
            text
        };
        spans.push(Span::styled(text, style));
        spans.push(Span::raw("  "));
    } else {
        spans.push(Span::raw(" "));
    }
    for (i, (key, label)) in footer_hints(app).into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("  ", theme::muted()));
        }
        spans.push(Span::styled(key, theme::key()));
        spans.push(Span::styled(format!(" {label}"), theme::secondary()));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_loading(frame: &mut Frame<'_>, app: &TuiApp, area: Rect) {
    let mut lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            format!(
                "  {} Connecting to {}…",
                charts::spinner(app.now_ms()),
                app.project_title()
            ),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )),
    ];
    if let Some(srv) = app.active_server() {
        lines.push(Line::from(Span::styled(
            format!("  server: {} ({})", srv.name, srv.server_url),
            theme::muted(),
        )));
    }
    if app.projects.is_empty() {
        lines.push(Line::from(Span::styled(
            "  Waiting for project list… (S switches server, q quits)",
            theme::muted(),
        )));
    }
    frame.render_widget(
        Paragraph::new(lines).block(theme::panel(" Loading ".to_string(), false)),
        area,
    );
}

// ---------------------------------------------------------------------------
// Sidebar
// ---------------------------------------------------------------------------

fn render_sidebar(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    // Same focus treatment as the main panes: accent divider + heading-coloured title (#157).
    let focused = app.focus == FocusZone::SidebarProjects;
    app.register_click(area, ClickTarget::Pane(FocusZone::SidebarProjects));
    let block = Block::default()
        .borders(Borders::RIGHT)
        .border_type(BorderType::Rounded)
        .border_style(theme::border(focused));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 3 || inner.width < 8 {
        return;
    }
    let w = inner.width as usize;

    // Fixed blocks: server row (1) + spacer (1) + views header (1) + 7 views + footer (1).
    let views_h: u16 = 1 + ActiveView::ALL.len() as u16;
    let fixed = 2 + views_h + 1 + 1;
    let compact = inner.height < fixed + 3;
    let mut y: u16 = 0;

    // Server switcher row
    let server_label = app
        .active_server()
        .map_or_else(|| "no server".to_string(), |s| s.name.clone());
    let segs = vec![seg_click(
        Span::styled(
            pad_right(
                &format!(" ⇄ {} ", truncate(&server_label, w.saturating_sub(8))),
                w.saturating_sub(4),
            ) + "[S]",
            Style::default()
                .fg(Color::Blue)
                .add_modifier(Modifier::BOLD),
        ),
        ClickTarget::OpenServerSwitcher,
    )];
    render_segments(frame, app, row_rect(inner, y), segs);
    y += if compact { 1 } else { 2 };

    // Projects
    let projects_h = inner
        .height
        .saturating_sub(y)
        .saturating_sub(views_h)
        .saturating_sub(if compact { 1 } else { 2 });
    if projects_h >= 2 {
        let header = Line::from(vec![Span::styled(
            format!(" PROJECTS ({})", app.projects.len()),
            section_style(focused),
        )]);
        frame.render_widget(Paragraph::new(header), row_rect(inner, y));
        y += 1;
        let visible = (projects_h - 1) as usize;
        let sel = app.sidebar_project_idx;
        let start = if sel >= visible { sel + 1 - visible } else { 0 };
        let rows: Vec<(usize, Line<'static>)> = app
            .projects
            .iter()
            .enumerate()
            .skip(start)
            .take(visible)
            .map(|(i, p)| {
                let is_active = app.active_project_id.as_deref() == Some(p.project.id.0.as_str());
                let badge = format!("{}/{}", p.done_tasks, p.total_tasks);
                let q_badge = if p.open_questions > 0 {
                    format!(" {}Q", p.open_questions)
                } else {
                    String::new()
                };
                let name_w = w.saturating_sub(3 + badge.len() + q_badge.len() + 1);
                let mut style = if is_active {
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD)
                } else {
                    theme::text()
                };
                let selected = focused && i == sel;
                let tint = |s: Style| if selected { theme::selection(true) } else { s };
                if selected {
                    style = theme::selection(true);
                }
                let marker = if is_active { " ● " } else { "   " };
                let mut spans = vec![
                    Span::styled(
                        marker,
                        tint(if is_active {
                            theme::fg(theme::palette().success)
                        } else {
                            theme::muted()
                        }),
                    ),
                    Span::styled(pad_right(&truncate(&p.project.name, name_w), name_w), style),
                    Span::styled(format!(" {badge}"), tint(theme::muted())),
                ];
                if !q_badge.is_empty() {
                    spans.push(Span::styled(q_badge, tint(theme::bold(Color::Yellow))));
                }
                (i, Line::from(spans))
            })
            .collect();
        if rows.is_empty() {
            frame.render_widget(
                Paragraph::new(Span::styled("   (no projects)", theme::muted())),
                row_rect(inner, y),
            );
        }
        for (row, (i, line)) in rows.into_iter().enumerate() {
            let r = row_rect(inner, y + row as u16);
            frame.render_widget(Paragraph::new(line), r);
            app.register_click(r, ClickTarget::SelectProject(i));
        }
        let list_rows = Rect::new(inner.x, inner.y + y, inner.width, projects_h - 1);
        let len = app.projects.len();
        defer_scrollbar(app, area.right() - 1, list_rows, len, start, focused);
        y += projects_h - 1;
        if !compact {
            y += 1;
        }
    }

    // Views
    if y < inner.height {
        frame.render_widget(
            Paragraph::new(Span::styled(" VIEWS", section_style(false))),
            row_rect(inner, y),
        );
        y += 1;
    }
    let blocking = app.blocking_badge_count();
    let mentions = app.mention_count();
    let unread = app.snapshot.as_ref().map_or(0, total_unread);
    let awaiting = app.awaiting_approval_count();
    let art_in_review = app.in_review_artifact_count();
    for v in ActiveView::ALL {
        if y >= inner.height.saturating_sub(1) {
            break;
        }
        let active = v == app.active_view;
        let base = if active {
            theme::active_item()
        } else {
            theme::secondary()
        };
        let (badge, badge_style) = match v {
            ActiveView::Inbox if blocking > 0 => (format!(" {blocking} "), theme::danger_badge()),
            ActiveView::Inbox if mentions > 0 => {
                (format!(" @{mentions} "), theme::badge(Color::LightCyan))
            }
            ActiveView::Rooms if unread > 0 => {
                (format!(" {unread} "), theme::badge(Color::LightBlue))
            }
            ActiveView::Party if awaiting > 0 => {
                (format!(" ! {awaiting} "), theme::badge(Color::Yellow))
            }
            ActiveView::Artifacts if art_in_review > 0 => {
                (format!(" {art_in_review} "), theme::badge(Color::Yellow))
            }
            _ => (String::new(), Style::default()),
        };
        let label = format!(
            "{}{} {}",
            if active { "▸" } else { " " },
            v.key_num(),
            v.label()
        );
        let label_w = w.saturating_sub(badge.chars().count());
        let line = Line::from(vec![
            Span::styled(pad_right(&label, label_w), base),
            Span::styled(badge, badge_style),
        ]);
        let r = row_rect(inner, y);
        frame.render_widget(Paragraph::new(line), r);
        app.register_click(r, ClickTarget::SelectView(v));
        y += 1;
    }

    // Footer: hide toggle
    let fy = inner.height - 1;
    if fy >= y {
        let segs = vec![
            seg_click(
                Span::styled(" ‹ b hide", theme::muted()),
                ClickTarget::ToggleSidebar,
            ),
            seg(Span::styled("  [ ] focus", theme::muted())),
        ];
        render_segments(frame, app, row_rect(inner, fy), segs);
    }
}

// ---------------------------------------------------------------------------
// 1. Overview
// ---------------------------------------------------------------------------

fn render_overview(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    let Some(snap) = app.snapshot.as_ref() else {
        return;
    };
    let wide = area.width >= 110;
    let (left_area, right_area) = if wide {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
            .split(area);
        (cols[0], Some(share_wall(cols[1])))
    } else {
        (area, None)
    };

    let left_inner_w = left_area.width.saturating_sub(2) as usize;
    let mut progress = overview_progress_lines(snap, left_inner_w);
    let pace = overview_pace_lines(snap, app.now_ms());
    let content = Rect::new(
        left_area.x + 1,
        left_area.y + 1,
        left_area.width.saturating_sub(2),
        left_area.height.saturating_sub(2),
    );

    if let Some(right) = right_area {
        let total = wrapped_rows(&progress, content.width);
        let scroll = clamp_top_scroll(app, &progress, content);
        frame.render_widget(
            Paragraph::new(progress)
                .block(theme::panel(" Milestones & Epics ".into(), true))
                .scroll((scroll, 0)),
            left_area,
        );
        defer_scrollbar(
            app,
            left_area.right() - 1,
            content,
            total,
            usize::from(scroll),
            true,
        );
        let wall = capture_wall(frame, right, true);
        frame.render_widget(
            Paragraph::new(pace)
                .wrap(Wrap { trim: false })
                .block(theme::panel(" Project & Pace ".into(), false)),
            right,
        );
        join_wall(frame, wall, true);
    } else {
        let mut all = pace;
        all.push(Line::from(""));
        all.append(&mut progress);
        let total = wrapped_rows(&all, content.width);
        let scroll = clamp_top_scroll(app, &all, content);
        frame.render_widget(
            Paragraph::new(all)
                .block(theme::panel(" Overview ".into(), true))
                .scroll((scroll, 0)),
            left_area,
        );
        defer_scrollbar(
            app,
            left_area.right() - 1,
            content,
            total,
            usize::from(scroll),
            true,
        );
    }
}

fn overview_progress_lines(snap: &TuiSnapshot, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let m = &snap.metrics;
    let ms_rollups: HashMap<&str, _> = m
        .milestone_rollups
        .iter()
        .map(|r| (r.milestone_id.0.as_str(), r))
        .collect();
    let epic_rollups: HashMap<&str, _> = m
        .epic_rollups
        .iter()
        .map(|r| (r.epic_id.0.as_str(), r))
        .collect();

    // Fixed columns: code(5) + sp + title + sp + bar + sp + pct(4) + sp + counts(7)
    let title_w = width
        .saturating_sub(5 + 1 + 1 + BAR_WIDTH + 1 + 4 + 1 + 7)
        .max(8);

    let mut milestones: Vec<_> = snap.milestones.iter().collect();
    milestones.sort_by_key(|ms| {
        (
            ms.status != estado_core::domain::MilestoneStatus::Open,
            ms.sort_order,
            ms.num,
        )
    });

    lines.push(section_line("MILESTONES"));
    if milestones.is_empty() {
        lines.push(Line::from(Span::styled(
            "  (no milestones yet)",
            theme::muted(),
        )));
    }
    for ms in &milestones {
        let (pct, done, total) = ms_rollups
            .get(ms.id.0.as_str())
            .map_or((0, 0, 0), |r| (r.pct, r.done_tasks, r.total_tasks));
        let color = if pct >= 100 {
            Color::Green
        } else {
            Color::Cyan
        };
        lines.push(progress_row(
            &ProgressRow {
                indent: "",
                code: ms.code(),
                title: &ms.title,
                pct,
                done,
                total,
                color,
                bold: true,
            },
            title_w,
        ));
        if let Some(target) = &ms.target_date {
            lines.push(Line::from(Span::styled(
                format!("      target {target}"),
                theme::muted(),
            )));
        }
        let mut epics: Vec<_> = snap
            .epics
            .iter()
            .filter(|e| e.milestone_id.as_ref() == Some(&ms.id))
            .collect();
        epics.sort_by_key(|e| (e.sort_order, e.num));
        for e in epics {
            lines.push(epic_line(
                e,
                epic_rollups.get(e.id.0.as_str()).copied(),
                title_w,
            ));
        }
    }

    let mut ungrouped: Vec<_> = snap
        .epics
        .iter()
        .filter(|e| e.milestone_id.is_none())
        .collect();
    if !ungrouped.is_empty() {
        ungrouped.sort_by_key(|e| (e.sort_order, e.num));
        lines.push(Line::from(""));
        lines.push(section_line("UNGROUPED EPICS"));
        for e in ungrouped {
            lines.push(epic_line(
                e,
                epic_rollups.get(e.id.0.as_str()).copied(),
                title_w,
            ));
        }
    }
    lines
}

struct ProgressRow<'a> {
    indent: &'a str,
    code: String,
    title: &'a str,
    pct: u8,
    done: usize,
    total: usize,
    color: Color,
    bold: bool,
}

/// `code  title……………  ████░░░░  42% 3/7` with fixed columns so bars line up.
fn progress_row(r: &ProgressRow<'_>, title_w: usize) -> Line<'static> {
    let tw = title_w.saturating_sub(r.indent.chars().count());
    let mut title_style = theme::text();
    if r.bold {
        title_style = title_style.add_modifier(Modifier::BOLD);
    }
    let mut spans = vec![
        Span::raw(r.indent.to_string()),
        Span::styled(
            format!("{:<5} ", r.code),
            Style::default().fg(r.color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(pad_right(&truncate(r.title, tw), tw), title_style),
        Span::raw(" "),
    ];
    spans.extend(progress_spans(
        r.pct,
        BAR_WIDTH,
        &theme::palette().progress_ramp,
    ));
    spans.push(Span::styled(
        format!(" {:>3}%", r.pct),
        theme::text().add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(
        format!(" {}/{}", r.done, r.total),
        theme::muted(),
    ));
    Line::from(spans)
}

fn epic_line(
    e: &estado_core::domain::Epic,
    rollup: Option<&estado_core::metrics::EpicRollup>,
    title_w: usize,
) -> Line<'static> {
    let (pct, done, total) = rollup.map_or((0, 0, 0), |r| (r.pct, r.done_tasks, r.total_tasks));
    let color = if pct >= 100 {
        Color::Green
    } else if rollup.is_some_and(|r| r.stalled > 0) {
        Color::LightRed
    } else {
        Color::Magenta
    };
    let mut line = progress_row(
        &ProgressRow {
            indent: "  ",
            code: e.code(),
            title: &e.title,
            pct,
            done,
            total,
            color,
            bold: false,
        },
        title_w,
    );
    if let Some(r) = rollup {
        if r.in_progress > 0 {
            line.spans.push(Span::styled(
                format!(" ◐{}", r.in_progress),
                Style::default().fg(Color::Cyan),
            ));
        }
        if r.stalled > 0 {
            line.spans.push(Span::styled(
                format!(" ⚠{}", r.stalled),
                Style::default().fg(Color::LightRed),
            ));
        }
        if r.open_questions > 0 {
            line.spans.push(Span::styled(
                format!(" {}Q", r.open_questions),
                Style::default().fg(Color::Yellow),
            ));
        }
    }
    line
}

fn overview_pace_lines(snap: &TuiSnapshot, now_ms: i64) -> Vec<Line<'static>> {
    let p = &snap.project;
    let m = &snap.metrics;
    let mut lines = vec![
        section_line("PROJECT"),
        Line::from(vec![
            Span::styled(
                format!("  {}", p.name),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!(" ({})", p.slug), theme::muted()),
        ]),
    ];
    if !p.description.trim().is_empty() {
        lines.push(Line::from(format!("  {}", p.description.trim())));
    }
    lines.push(Line::from(vec![
        Span::styled("  code ", theme::muted()),
        Span::raw(p.code_mode.as_str()),
        Span::styled(" · trust ", theme::muted()),
        Span::raw(p.inbound_trust_policy.as_str()),
    ]));
    if p.paused {
        lines.push(Line::from(Span::styled(
            format!(
                "  ⏸ PAUSED{}",
                p.paused_reason
                    .as_deref()
                    .map(|r| format!(": {r}"))
                    .unwrap_or_default()
            ),
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        )));
    }

    lines.push(Line::from(""));
    lines.push(section_line("PACE"));
    let eta = match &m.eta_summary {
        Some(band) => eta_spans(band, snap),
        None => vec![Span::styled("calculating…", theme::muted())],
    };
    let mut eta_line = vec![Span::styled("  ETA   ", theme::muted())];
    eta_line.extend(eta);
    lines.push(Line::from(eta_line));

    if let Some(b) = &m.burnup {
        let mut spans = vec![
            Span::styled("  Scope ", theme::muted()),
            Span::styled(
                format!("{}/{} pts", b.done_weight, b.total_weight),
                theme::text().add_modifier(Modifier::BOLD),
            ),
        ];
        if b.scope_added_weight != 0 {
            spans.push(Span::styled(
                format!(" (+{} added)", b.scope_added_weight),
                Style::default().fg(Color::Yellow),
            ));
        }
        lines.push(Line::from(spans));
        lines.extend(burnup_lines(b, 24));
    }

    let live: Vec<&Task> = snap
        .tasks
        .iter()
        .filter(|t| t.deleted_at_ms.is_none())
        .collect();
    let count = |pred: &dyn Fn(&Task) -> bool| live.iter().filter(|t| pred(t)).count();
    let active = count(&|t| matches!(t.status, TaskStatus::InProgress | TaskStatus::InReview));
    let stalled = count(&|t| matches!(t.status, TaskStatus::Stalled | TaskStatus::Failed));
    let pending = count(&|t| t.status == TaskStatus::Defined);
    let done = count(&|t| t.status == TaskStatus::Done);
    lines.push(Line::from(vec![
        Span::styled("  Tasks ", theme::muted()),
        Span::styled(format!("{active} active"), Style::default().fg(Color::Cyan)),
        Span::styled(" · ", theme::muted()),
        Span::styled(
            format!("{stalled} stalled"),
            Style::default().fg(if stalled > 0 {
                Color::LightRed
            } else {
                theme::palette().text
            }),
        ),
        Span::styled(" · ", theme::muted()),
        Span::raw(format!("{pending} pending")),
        Span::styled(" · ", theme::muted()),
        Span::styled(format!("{done} done"), Style::default().fg(Color::Green)),
    ]));
    let open_qs: Vec<&Question> = snap
        .questions
        .iter()
        .filter(|q| q.state == QuestionState::Open)
        .collect();
    let blocking_qs = open_qs.iter().filter(|q| q.is_blocking()).count();
    lines.push(Line::from(vec![
        Span::styled("  Open Q ", theme::muted()),
        Span::styled(
            format!("{}", open_qs.len()),
            Style::default()
                .fg(if open_qs.is_empty() {
                    theme::palette().text
                } else {
                    Color::Yellow
                })
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            if blocking_qs > 0 {
                format!(" ({blocking_qs} blocking)")
            } else {
                String::new()
            },
            Style::default().fg(Color::Red),
        ),
    ]));
    let online = snap
        .agents
        .iter()
        .filter(|a| effective_presence(a, now_ms) != PresenceState::Offline)
        .count();
    lines.push(Line::from(vec![
        Span::styled("  Agents ", theme::muted()),
        Span::raw(format!("{online} online / {} joined", snap.agents.len())),
    ]));
    if snap.metrics.burnup.is_none() && snap.metrics.eta_summary.is_none() {
        lines.push(Line::from(Span::styled(
            "  (metrics unavailable)",
            theme::muted(),
        )));
    }

    if let Some(nd) = &m.next_deliverable {
        lines.push(Line::from(""));
        lines.push(section_line("NEXT DELIVERABLE"));
        lines.push(Line::from(vec![
            Span::styled(
                format!("  {} ", nd.code),
                Style::default()
                    .fg(Color::Magenta)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                nd.title.clone(),
                Style::default().add_modifier(Modifier::BOLD),
            ),
        ]));
        if !nd.outcome.trim().is_empty() {
            lines.push(Line::from(Span::styled(
                format!("  {}", collapse_whitespace(&nd.outcome)),
                theme::secondary(),
            )));
        }
        lines.push(Line::from(Span::styled(
            format!("  {} task(s) left · {}%", nd.remaining_tasks, nd.pct),
            theme::muted(),
        )));
    }

    if let Some(cp) = &m.critical_path
        && !cp.chain.is_empty()
    {
        lines.push(Line::from(""));
        lines.push(section_line("CRITICAL PATH"));
        let chain: Vec<String> = cp
            .chain
            .iter()
            .map(|id| task_code(snap, id).unwrap_or_else(|| id.0.clone()))
            .collect();
        lines.push(Line::from(Span::styled(
            format!("  {}", chain.join(" → ")),
            Style::default().fg(Color::Yellow),
        )));
        if let Some(head) = &cp.bottleneck_head
            && let Some(t) = snap.tasks.iter().find(|t| &t.id == head)
        {
            lines.push(Line::from(vec![
                Span::styled("  Bottleneck ", theme::muted()),
                Span::styled(
                    format!("#{} ", t.code),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::raw(t.title.clone()),
                Span::styled(format!(" · {}%", t.effective_pct()), theme::muted()),
            ]));
        }
    }
    lines
}

/// Braille burn-up chart (`#157`): done work as a filled area under the total-scope line.
fn burnup_lines(b: &estado_core::metrics::BurnupSeries, width: usize) -> Vec<Line<'static>> {
    if b.points.len() < 2 {
        return Vec::new();
    }
    let done: Vec<f64> = b.points.iter().map(|p| f64::from(p.done_weight)).collect();
    let scope: Vec<f64> = b
        .points
        .iter()
        .map(|p| f64::from(p.total_scope_weight))
        .collect();
    let max = scope.iter().chain(done.iter()).copied().fold(0.0, f64::max);
    charts::braille_chart(&done, &scope, max, width, 3)
        .into_iter()
        .map(|row| {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(row.into_iter().map(|cell| {
                let style = if cell.primary {
                    theme::fg(theme::palette().success)
                } else {
                    theme::muted()
                };
                Span::styled(cell.ch.to_string(), style)
            }));
            Line::from(spans)
        })
        .collect()
}

fn eta_spans(band: &EtaBand, snap: &TuiSnapshot) -> Vec<Span<'static>> {
    match band {
        EtaBand::Complete => vec![Span::styled(
            "✓ complete",
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        )],
        EtaBand::Calibrating {
            samples,
            min_required,
        } => vec![Span::styled(
            format!("calibrating ({samples}/{min_required} samples)"),
            theme::secondary(),
        )],
        EtaBand::Estimate {
            p50_ms,
            p85_ms,
            active_workers,
        } => vec![
            Span::styled(
                format!(
                    "~{}–{}",
                    format_duration_ms(*p50_ms),
                    format_duration_ms(*p85_ms)
                ),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" (p50–p85 · {active_workers} worker(s))"),
                theme::muted(),
            ),
        ],
        EtaBand::Blocked {
            blocking_questions,
            unblocked_p50_ms,
            unblocked_p85_ms,
        } => {
            let codes: Vec<String> = blocking_questions
                .iter()
                .map(|qid| {
                    snap.questions
                        .iter()
                        .find(|q| &q.id == qid)
                        .map_or_else(|| qid.0.clone(), Question::code)
                })
                .collect();
            let mut spans = vec![Span::styled(
                format!("blocked on {}", codes.join(", ")),
                Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
            )];
            if let (Some(a), Some(b)) = (unblocked_p50_ms, unblocked_p85_ms) {
                spans.push(Span::styled(
                    format!(
                        " (then ~{}–{})",
                        format_duration_ms(*a),
                        format_duration_ms(*b)
                    ),
                    theme::muted(),
                ));
            }
            spans
        }
    }
}

// ---------------------------------------------------------------------------
// 2. Board + Task Inspector
// ---------------------------------------------------------------------------

/// Split a view into list + detail: side by side on wide terminals, stacked on narrow ones.
/// Either way the detail pane starts on the list's border so they share one wall (#167). The
/// flag says whether they sit side by side.
fn split_main(area: Rect, left_pct: u16) -> (Rect, Rect, bool) {
    let wide = area.width >= WIDE_SPLIT_MIN_WIDTH;
    let parts = Layout::default()
        .direction(if wide {
            Direction::Horizontal
        } else {
            Direction::Vertical
        })
        .constraints([
            Constraint::Percentage(left_pct),
            Constraint::Percentage(100 - left_pct),
        ])
        .split(area);
    if wide {
        (parts[0], share_wall(parts[1]), true)
    } else {
        (parts[0], share_row(parts[1]), false)
    }
}

fn render_board(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    let (list_area, inspector_area, side_by_side) = split_main(area, 55);
    let rows = app.board_rows();
    let now_ms = app.now_ms();

    let (items, open_count, total) = {
        let Some(snap) = app.snapshot.as_ref() else {
            return;
        };
        let items: Vec<ListItem<'static>> = rows
            .iter()
            .map(|r| ListItem::new(board_row_line(snap, r, now_ms)))
            .collect();
        let live = snap.tasks.iter().filter(|t| t.deleted_at_ms.is_none());
        let total = live.clone().count();
        let open = live.filter(|t| !t.status.is_terminal()).count();
        (items, open, total)
    };

    let filter = if app.show_all { "all" } else { "open" };
    // #162: the sort (when not the default) and the local filter ride in the top border.
    let mut meta = format!(" {open_count} open / {total} [{filter}]");
    if app.board_sort != BoardSort::Priority {
        meta.push_str(&format!(" ↕{}", app.board_sort.label()));
    }
    if let Some(f) = &app.board_filter {
        meta.push_str(&format!(" ⧩ {}", truncate(&f.raw, 28)));
    }
    meta.push(' ');
    let focused = app.focus == FocusZone::MainList;
    let task_rows: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| matches!(r, BoardRow::TaskRow { .. }))
        .map(|(i, _)| i)
        .collect();
    let pos = app
        .board_state
        .selected()
        .and_then(|sel| task_rows.iter().position(|&i| i == sel))
        .map(|p| (p + 1, task_rows.len()));
    let block = list_block(
        " Board ".into(),
        meta,
        pos,
        focused,
        list_area.width,
        side_by_side,
    );
    let inner = block.inner(list_area);
    frame.render_widget(block, list_area);
    app.register_click(list_area, ClickTarget::Pane(FocusZone::MainList));
    if items.is_empty() {
        let hint = if app.board_filter.is_some() {
            "  No task matches the filter: f changes it, an empty filter clears it."
        } else {
            "  Press n to create one, or a to show done/cancelled."
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(""),
                Line::from(Span::styled("  No tasks here.", theme::muted())),
                Line::from(Span::styled(hint, theme::muted())),
            ]),
            inner,
        );
    } else {
        let len = items.len();
        let list = List::new(items)
            .highlight_style(theme::selection(focused))
            .highlight_symbol("▸ ");
        frame.render_stateful_widget(list, inner, &mut app.board_state);
        let offset = app.board_state.offset();
        defer_scrollbar(app, list_area.right() - 1, inner, len, offset, focused);
        register_list_rows(
            app,
            inner,
            offset,
            len,
            |i| matches!(rows.get(i), Some(BoardRow::TaskRow { .. })),
            ClickTarget::SelectListRow,
        );
    }

    let wall = capture_wall(frame, inspector_area, side_by_side);
    render_board_inspector(frame, app, inspector_area);
    let detail_focused = app.focus == FocusZone::MainSecondary;
    join_wall(frame, wall, focused || detail_focused);
}

fn board_row_line(snap: &TuiSnapshot, row: &BoardRow, now_ms: i64) -> Line<'static> {
    match row {
        BoardRow::SectionHeader { label, count } => {
            let color = match label.as_str() {
                "IN PROGRESS" => Color::Cyan,
                "PENDING" => theme::palette().text,
                _ => Color::Green,
            };
            Line::from(vec![
                Span::styled(
                    format!("── {label} "),
                    Style::default().fg(color).add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("· {count}"), theme::muted()),
            ])
        }
        BoardRow::TaskRow {
            task_idx,
            is_subtask,
        } => {
            let Some(t) = snap.tasks.get(*task_idx) else {
                return Line::from("");
            };
            let (badge, color) = task_status_badge(t.status);
            let mut spans = Vec::new();
            if *is_subtask {
                spans.push(Span::styled("  └ ", theme::muted()));
            }
            spans.push(Span::styled(
                format!("{:<6}", t.code),
                theme::text().add_modifier(Modifier::BOLD),
            ));
            spans.push(Span::styled(
                format!("P{} ", t.priority),
                priority_color(t.priority),
            ));
            spans.push(Span::styled(format!("{badge:<7} "), color));
            spans.push(Span::styled(
                format!("{:>3}% ", t.effective_pct()),
                theme::muted(),
            ));
            if let Some(agent) = snap.active_working_agent_for_task(t) {
                let awaiting = effective_presence(agent, now_ms) == PresenceState::AwaitingApproval;
                spans.push(Span::styled(
                    format!(" @{} ", short_handle(&agent.agent.handle)),
                    theme::badge(if awaiting {
                        Color::Yellow
                    } else {
                        Color::Green
                    }),
                ));
                spans.push(Span::raw(" "));
            }
            let title_style = if t.status.is_terminal() {
                theme::muted()
            } else {
                theme::text()
            };
            spans.push(Span::styled(t.title.clone(), title_style));
            if let Some(msg) = t
                .status_msg
                .as_deref()
                .map(collapse_whitespace)
                .filter(|m| !m.is_empty())
                && !t.status.is_terminal()
            {
                spans.push(Span::styled(format!(" — {msg}"), theme::muted()));
            }
            Line::from(spans)
        }
    }
}

fn render_board_inspector(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    let focused = app.focus == FocusZone::MainSecondary;
    let (title, task_id) = match app.selected_task() {
        Some(t) => (format!(" #{} Inspector ", t.code), Some(t.id.0.clone())),
        None => (" Inspector ".to_string(), None),
    };
    let block = theme::panel(title, focused).title_bottom(theme::hints_line(
        &[("→", "focus"), ("Tab", "switch"), ("c", "chat")],
        focused,
    ));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    app.register_click(area, ClickTarget::SelectSecondaryRow(0));
    if inner.height < 3 {
        return;
    }

    let chat_count = task_id
        .as_deref()
        .filter(|id| app.active_entity_key.as_deref() == Some(format!("task:{id}").as_str()))
        .map(|_| app.active_entity_messages.len());

    // Tab bar
    let mut segs = Vec::new();
    for tab in [
        BoardInspectorTab::Details,
        BoardInspectorTab::Capsule,
        BoardInspectorTab::Chat,
    ] {
        let label = match (tab, chat_count) {
            (BoardInspectorTab::Chat, Some(n)) if n > 0 => format!(" {} ({n}) ", tab.label()),
            _ => format!(" {} ", tab.label()),
        };
        let style = if tab == app.board_inspector_tab {
            theme::badge(Color::Cyan)
        } else {
            theme::secondary()
        };
        segs.push(seg_click(
            Span::styled(label, style),
            ClickTarget::SelectBoardInspectorTab(tab),
        ));
        segs.push(seg(Span::raw(" ")));
    }
    render_segments(frame, app, row_rect(inner, 0), segs);

    let content = Rect::new(inner.x, inner.y + 2, inner.width, inner.height - 2);
    let Some(snap) = app.snapshot.as_ref() else {
        return;
    };
    let Some(task) = app.selected_task() else {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "  Select a task to inspect it.",
                theme::muted(),
            )),
            content,
        );
        return;
    };
    let width = content.width as usize;
    let now_ms = app.now_ms();

    match app.board_inspector_tab {
        BoardInspectorTab::Details => {
            let lines = task_detail_lines(snap, task, now_ms, width);
            render_detail_body(frame, app, area, content, lines, focused);
        }
        BoardInspectorTab::Capsule => {
            let lines = if app.active_capsule_task_id.as_deref() == Some(task.id.0.as_str()) {
                match &app.active_capsule {
                    Some(cap) => capsule_lines(snap, cap, now_ms, width),
                    None => vec![
                        Line::from(Span::styled(
                            "  No Context Capsule recorded yet.",
                            theme::muted(),
                        )),
                        Line::from(Span::styled(
                            "  Agents add one with `estado checkpoint <code> \"<note>\"`.",
                            theme::muted(),
                        )),
                    ],
                }
            } else {
                vec![Line::from(Span::styled(
                    format!("  {} Loading capsule…", charts::spinner(now_ms)),
                    theme::muted(),
                ))]
            };
            render_detail_body(frame, app, area, content, lines, focused);
        }
        BoardInspectorTab::Chat => {
            let key = format!("task:{}", task.id.0);
            let target = InlineReplyTarget::Entity {
                entity_kind: estado_core::domain::EntityKind::Task,
                entity_id: task.id.0.clone(),
                label: format!("Task #{}", task.code),
            };
            let (msg_area, dock_area) = split_with_inline_composer(content, app, Some(&target));
            let loaded = app.active_entity_key.as_deref() == Some(key.as_str());
            let lines = if loaded {
                if app.active_entity_messages.is_empty() {
                    note_lines("  No messages yet — press c to start the conversation.")
                } else {
                    chat_lines(Some(snap), &app.active_entity_messages, now_ms, width)
                }
            } else {
                note_lines(&format!("  {} Loading chat…", charts::spinner(now_ms)))
            };
            let msgs = app.active_entity_messages.len();
            let chat = (loaded && msgs > 0).then_some((key.as_str(), msgs));
            render_chat_body(frame, app, area, msg_area, chat, lines);
            if let Some(dock) = dock_area {
                render_inline_composer(frame, app, dock, &target);
            }
        }
    }
}

fn task_detail_lines(
    snap: &TuiSnapshot,
    t: &Task,
    now_ms: i64,
    width: usize,
) -> Vec<Line<'static>> {
    let (badge, color) = task_status_badge(t.status);
    let mut lines = vec![
        Line::from(Span::styled(
            t.title.clone(),
            theme::text().add_modifier(Modifier::BOLD),
        )),
        Line::from(vec![
            Span::styled(format!("{badge} "), color.add_modifier(Modifier::BOLD)),
            Span::styled(format!("{}% ", t.effective_pct()), theme::text()),
            Span::styled(format!("· P{} ", t.priority), priority_color(t.priority)),
            Span::styled(format!("· {} ", t.size.as_str()), theme::muted()),
            Span::styled(
                format!(
                    "· updated {} ago",
                    format_relative_time(now_ms, t.updated_at_ms)
                ),
                theme::muted(),
            ),
        ]),
        Line::from(""),
    ];
    if let Some(pid) = &t.assignee_principal_id {
        lines.push(kv_line(
            "Assignee",
            snap.resolve_handle(&pid.0),
            Color::Cyan,
        ));
    }
    if let Some(agent) = snap.active_working_agent_for_task(t) {
        lines.push(kv_line(
            "Working now",
            format!(
                "@{} ({})",
                agent.agent.handle,
                effective_presence(agent, now_ms).as_str()
            ),
            Color::Green,
        ));
    }
    if let Some(eid) = &t.epic_id
        && let Some(e) = snap.epics.iter().find(|e| &e.id == eid)
    {
        lines.push(kv_line(
            "Epic",
            format!("{} {}", e.code(), e.title),
            Color::Magenta,
        ));
    }
    if let Some(mid) = &t.milestone_id
        && let Some(m) = snap.milestones.iter().find(|m| &m.id == mid)
    {
        lines.push(kv_line(
            "Milestone",
            format!("{} {}", m.code(), m.title),
            Color::Magenta,
        ));
    }
    if let Some(parent) = &t.parent_task_id
        && let Some(code) = task_code(snap, parent)
    {
        lines.push(kv_line("Parent", format!("#{code}"), theme::palette().text));
    }
    if let Some(b) = &t.branch {
        lines.push(kv_line("Branch", b.clone(), Color::Green));
    }
    if let Some(sha) = &t.commit_sha {
        lines.push(kv_line("Commit", truncate(sha, 12), Color::Green));
    } else if t.no_commit {
        lines.push(kv_line(
            "Commit",
            "not required".to_string(),
            theme::palette().text,
        ));
    }
    if let Some(pr) = &t.pr_url {
        lines.push(kv_line("PR", pr.clone(), Color::LightBlue));
    }
    if !t.area_tags.is_empty() {
        lines.push(kv_line(
            "Areas",
            t.area_tags.join(", "),
            theme::palette().text,
        ));
    }
    if t.active_ms_accum > 0 || t.blocked_ms_accum > 0 {
        lines.push(kv_line(
            "Time",
            format!(
                "{} active · {} blocked",
                format_duration_ms(t.active_ms_accum),
                format_duration_ms(t.blocked_ms_accum)
            ),
            theme::palette().text,
        ));
    }
    if t.pace_drift_level > 0 {
        lines.push(kv_line(
            "Pace",
            if t.pace_drift_level >= 2 {
                "⚠ over 2× p85 estimate".to_string()
            } else {
                "running over 1.5× p85 estimate".to_string()
            },
            Color::Yellow,
        ));
    }
    if let Some(stall) = t.stall_reason.as_deref().filter(|s| !s.trim().is_empty()) {
        lines.push(Line::from(""));
        lines.push(section_line("STALLED"));
        lines.push(Line::from(Span::styled(
            stall.to_string(),
            Style::default().fg(Color::LightRed),
        )));
    }
    if let Some(msg) = t.status_msg.as_deref().filter(|s| !s.trim().is_empty()) {
        lines.push(Line::from(""));
        lines.push(section_line("LATEST UPDATE"));
        push_md(&mut lines, msg, width, Style::default());
    }
    let linked_arts: Vec<&super::state::TuiArtifactWire> = snap
        .artifacts
        .iter()
        .filter(|a| {
            a.artifact.entity_kind == Some(estado_core::domain::EntityKind::Task)
                && a.artifact.entity_id.as_deref() == Some(t.id.0.as_str())
        })
        .collect();
    if !linked_arts.is_empty() {
        lines.push(Line::from(""));
        lines.push(section_line("ARTIFACTS"));
        for a in linked_arts {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {} ", a.code()),
                    Style::default()
                        .fg(Color::Green)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(
                        "[{} · {}] ",
                        a.artifact.kind.as_str(),
                        a.artifact.status.as_str()
                    ),
                    artifact_status_color(a.artifact.status),
                ),
                Span::styled(a.artifact.title.clone(), theme::text()),
            ]));
        }
    }
    let mut subtasks: Vec<&Task> = snap
        .tasks
        .iter()
        .filter(|s| s.parent_task_id.as_ref() == Some(&t.id) && s.deleted_at_ms.is_none())
        .collect();
    if !subtasks.is_empty() {
        subtasks.sort_by_key(|s| s.sub_num.unwrap_or(0));
        let done = subtasks
            .iter()
            .filter(|s| s.status == TaskStatus::Done)
            .count();
        lines.push(Line::from(""));
        lines.push(section_line(&format!("SUBTASKS {done}/{}", subtasks.len())));
        for s in subtasks {
            let (b, c) = task_status_badge(s.status);
            lines.push(Line::from(vec![
                Span::styled(
                    if s.status == TaskStatus::Done {
                        "  ✓ "
                    } else {
                        "  ○ "
                    },
                    c,
                ),
                Span::styled(
                    format!("{:<6}", s.code),
                    Style::default().add_modifier(Modifier::BOLD),
                ),
                Span::styled(format!("{b:<7} "), c),
                Span::raw(s.title.clone()),
            ]));
        }
    }
    if !t.description.trim().is_empty() {
        lines.push(Line::from(""));
        lines.push(section_line("DESCRIPTION"));
        push_md(&mut lines, &t.description, width, Style::default());
    }
    lines
}

fn capsule_lines(
    snap: &TuiSnapshot,
    cap: &estado_core::domain::ContextCapsule,
    now_ms: i64,
    width: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(note) = cap
        .checkpoint_note
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        lines.push(section_line("LAST CHECKPOINT"));
        let by = cap
            .checkpointed_by
            .as_ref()
            .map(|p| snap.resolve_handle(&p.0))
            .unwrap_or_default();
        let when = cap
            .checkpointed_at_ms
            .map(|ts| format!("{} ago", format_relative_time(now_ms, ts)))
            .unwrap_or_default();
        if !by.is_empty() || !when.is_empty() {
            lines.push(Line::from(Span::styled(
                format!("{by} {when}").trim().to_string(),
                theme::muted(),
            )));
        }
        push_md(&mut lines, note, width, theme::text());
        lines.push(Line::from(""));
    }
    if !cap.goal.trim().is_empty() {
        lines.push(section_line("GOAL"));
        push_md(&mut lines, &cap.goal, width, Style::default());
        lines.push(Line::from(""));
    }
    if !cap.acceptance_criteria.trim().is_empty() {
        lines.push(section_line("ACCEPTANCE"));
        push_md(
            &mut lines,
            &cap.acceptance_criteria,
            width,
            Style::default(),
        );
        lines.push(Line::from(""));
    }
    let (test_label, test_color) = match cap.test_status {
        TestStatus::Passing => ("passing", Color::Green),
        TestStatus::Failing => ("failing", Color::Red),
        TestStatus::Skipped => ("skipped", Color::Yellow),
        TestStatus::Unknown => ("unknown", theme::palette().text),
    };
    lines.push(Line::from(vec![
        Span::styled("Tests: ", theme::secondary().add_modifier(Modifier::BOLD)),
        Span::styled(
            test_label,
            Style::default().fg(test_color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            cap.test_summary
                .as_deref()
                .map(|s| format!(" — {}", collapse_whitespace(s)))
                .unwrap_or_default(),
            theme::muted(),
        ),
    ]));
    if let Some(b) = &cap.branch {
        lines.push(kv_line("Branch", b.clone(), Color::Green));
    }
    if let Some(sha) = &cap.commit_sha {
        lines.push(kv_line("Commit", truncate(sha, 12), Color::Green));
    }
    if let Some(pr) = &cap.pr_url {
        lines.push(kv_line("PR", pr.clone(), Color::LightBlue));
    }
    let bullets = |lines: &mut Vec<Line<'static>>, title: &str, items: &[String], color: Color| {
        if items.is_empty() {
            return;
        }
        lines.push(Line::from(""));
        lines.push(section_line(title));
        for it in items {
            lines.push(Line::from(vec![
                Span::styled("  • ", Style::default().fg(color)),
                Span::raw(it.clone()),
            ]));
        }
    };
    bullets(&mut lines, "REMAINING", &cap.remaining_steps, Color::Cyan);
    bullets(&mut lines, "PITFALLS", &cap.pitfalls, Color::LightRed);
    bullets(
        &mut lines,
        "FILES TOUCHED",
        &cap.files_touched,
        theme::palette().text,
    );
    let mut links: Vec<String> = cap.linked_questions.clone();
    links.extend(cap.linked_decisions.iter().cloned());
    bullets(&mut lines, "LINKED", &links, Color::Magenta);
    if !cap.plan_md.trim().is_empty() {
        lines.push(Line::from(""));
        lines.push(section_line("PLAN"));
        push_md(&mut lines, &cap.plan_md, width, Style::default());
    }
    lines
}

// ---------------------------------------------------------------------------
// 3. Calm Inbox
// ---------------------------------------------------------------------------

fn render_inbox(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    if area.height < 4 {
        return;
    }
    // Tier tab bar
    let (blocking, mentions, ready, background) = {
        let snap = app.snapshot.as_ref();
        let non_mention =
            |items: &[InboxItem]| items.iter().filter(|i| !is_mention_item(i)).count();
        (
            app.blocking_badge_count(),
            app.mention_count(),
            snap.map_or(0, |s| non_mention(&s.inbox.ready_fyi)),
            snap.map_or(0, |s| non_mention(&s.inbox.background)),
        )
    };
    let mut segs = vec![seg(Span::raw(" "))];
    for (tier, n, color) in [
        (InboxTierTab::Blocking, blocking, Color::Red),
        (InboxTierTab::Mentions, mentions, Color::LightCyan),
        (InboxTierTab::ReadyFyi, ready, Color::LightBlue),
        (InboxTierTab::Background, background, Color::Gray),
    ] {
        let active = tier == app.inbox_tier;
        let style = if active {
            theme::badge(color)
        } else {
            Style::default().fg(color)
        };
        segs.push(seg_click(
            Span::styled(format!(" {} {n} ", tier.label()), style),
            ClickTarget::SelectInboxTier(tier),
        ));
        segs.push(seg(Span::raw("  ")));
    }
    render_segments(frame, app, row_rect(area, 0), segs);
    let body = Rect::new(area.x, area.y + 1, area.width, area.height - 1);

    match app.inbox_tier {
        InboxTierTab::Blocking => render_inbox_blocking(frame, app, body),
        InboxTierTab::Mentions | InboxTierTab::ReadyFyi | InboxTierTab::Background => {
            render_inbox_items(frame, app, body);
        }
    }
}

fn render_inbox_blocking(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    let (left, right, side_by_side) = split_main(area, 48);
    let focused = app.focus == FocusZone::MainList;

    let (items, mention_lines) = {
        let qs = app.open_questions();
        let items: Vec<ListItem<'static>> = qs
            .iter()
            .map(|q| {
                let pending = app.pending_question_ids.contains(&q.id.0);
                ListItem::new(question_row(q, pending))
            })
            .collect();
        let snap = app.snapshot.as_ref();
        let now_ms = app.now_ms();
        let mentions: Vec<Line<'static>> = snap
            .map(|s| {
                s.inbox
                    .blocking
                    .iter()
                    .filter(|i| i.kind != "question.asked" && !is_mention_item(i))
                    .map(|i| inbox_item_row(i, now_ms))
                    .collect()
            })
            .unwrap_or_default();
        (items, mentions)
    };

    let (list_area, mentions_area) = if mention_lines.is_empty() || left.height < 10 {
        (left, None)
    } else {
        let h = (mention_lines.len() as u16 + 2).min(left.height / 2);
        let parts = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(4), Constraint::Length(h)])
            .split(left);
        (parts[0], Some(parts[1]))
    };

    let (title, meta) = if app.show_all {
        (" Questions ", format!(" {} [all] ", items.len()))
    } else {
        (" Open Questions ", format!(" {} ", items.len()))
    };
    let pos = list_pos(app.inbox_state.selected(), items.len());
    let block = list_block(
        title.into(),
        meta,
        pos,
        focused,
        list_area.width,
        side_by_side || mentions_area.is_some(),
    );
    let inner = block.inner(list_area);
    frame.render_widget(block, list_area);
    app.register_click(list_area, ClickTarget::Pane(FocusZone::MainList));
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(""),
                Line::from(Span::styled(
                    "  ✓ Nothing needs you right now.",
                    Style::default().fg(Color::Green),
                )),
            ]),
            inner,
        );
    } else {
        let len = items.len();
        let list = List::new(items)
            .highlight_style(theme::selection(focused))
            .highlight_symbol("▸ ");
        frame.render_stateful_widget(list, inner, &mut app.inbox_state);
        let offset = app.inbox_state.offset();
        defer_scrollbar(app, list_area.right() - 1, inner, len, offset, focused);
        register_list_rows(
            app,
            inner,
            offset,
            len,
            |_| true,
            ClickTarget::SelectListRow,
        );
    }

    if let Some(ma) = mentions_area {
        let n = mention_lines.len();
        let danger = theme::palette().danger;
        frame.render_widget(
            Paragraph::new(mention_lines).block(theme::callout(" Alerts ".into(), danger).title(
                Line::from(Span::styled(format!(" {n} "), theme::bold(danger))).right_aligned(),
            )),
            ma,
        );
    }

    // Question inspector
    let detail_focused = app.focus == FocusZone::MainSecondary;
    let block =
        theme::panel(" Question ".to_string(), detail_focused).title_bottom(theme::hints_line(
            &[
                ("→", "focus"),
                ("y", "accept pick"),
                ("a", "answer"),
                ("c", "discuss"),
            ],
            detail_focused,
        ));
    let inner = block.inner(right);
    let wall = capture_wall(frame, right, side_by_side);
    frame.render_widget(block, right);
    join_wall(frame, wall, focused || detail_focused);
    app.register_click(right, ClickTarget::SelectSecondaryRow(0));
    let Some(snap) = app.snapshot.as_ref() else {
        return;
    };
    let target = app.selected_question().map(|q| InlineReplyTarget::Entity {
        entity_kind: estado_core::domain::EntityKind::Question,
        entity_id: q.id.0.clone(),
        label: format!("Q{}", q.num),
    });
    let (body_area, dock_area) = split_with_inline_composer(inner, app, target.as_ref());
    let lines = match app.selected_question() {
        Some(q) => question_detail_lines(app, snap, q, body_area.width as usize),
        None => vec![Line::from(Span::styled(
            "  Select a question.",
            theme::muted(),
        ))],
    };
    render_detail_body(frame, app, right, body_area, lines, detail_focused);
    if let (Some(dock), Some(t)) = (dock_area, target.as_ref()) {
        render_inline_composer(frame, app, dock, t);
    }
}

fn question_row(q: &Question, pending: bool) -> Line<'static> {
    let open = q.state == QuestionState::Open;
    let mut spans = vec![Span::styled(
        format!("{:<5}", q.code()),
        if open {
            theme::fg(Color::Yellow)
        } else {
            theme::muted()
        }
        .add_modifier(Modifier::BOLD),
    )];
    spans.push(Span::styled(
        format!("P{} ", q.priority),
        priority_color(q.priority),
    ));
    if pending {
        spans.push(Span::styled(
            "answering… ",
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ));
    } else if !open {
        spans.push(Span::styled(
            match q.state {
                QuestionState::Answered => "✓ resolved ",
                _ => "✗ retired ",
            },
            Style::default().fg(Color::Green),
        ));
    } else if q.is_blocking() {
        spans.push(Span::styled(
            "BLOCKING ",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ));
    }
    spans.push(Span::styled(
        q.title.clone(),
        if open { theme::text() } else { theme::muted() },
    ));
    if open && let Some(pick) = &q.current_pick {
        let sure = q
            .current_pick_sure
            .map(|s| format!(" {s}%"))
            .unwrap_or_default();
        spans.push(Span::styled(
            format!(" → {}{sure}", truncate(pick, 40)),
            Style::default().fg(Color::Cyan),
        ));
    }
    Line::from(spans)
}

fn question_detail_lines(
    app: &TuiApp,
    snap: &TuiSnapshot,
    q: &Question,
    width: usize,
) -> Vec<Line<'static>> {
    let now_ms = app.now_ms();
    let open = q.state == QuestionState::Open;
    let mut lines = vec![Line::from(vec![
        Span::styled(
            format!("{} ", q.code()),
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(q.title.clone(), theme::text().add_modifier(Modifier::BOLD)),
    ])];
    let mut meta = vec![
        Span::styled(
            match q.state {
                QuestionState::Open => "OPEN".to_string(),
                QuestionState::Answered => "✓ RESOLVED".to_string(),
                QuestionState::Retired => "RETIRED".to_string(),
            },
            Style::default()
                .fg(if open { Color::Yellow } else { Color::Green })
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" · P{}", q.priority), priority_color(q.priority)),
    ];
    if q.is_blocking() {
        meta.push(Span::styled(
            " · BLOCKING",
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(by) = &q.asked_by {
        meta.push(Span::styled(
            format!(" · asked by {}", snap.resolve_handle(&by.0)),
            theme::muted(),
        ));
    }
    meta.push(Span::styled(
        format!(" · {} ago", format_relative_time(now_ms, q.created_at_ms)),
        theme::muted(),
    ));
    if let Some(tid) = &q.task_id
        && let Some(code) = task_code(snap, tid)
    {
        meta.push(Span::styled(format!(" · task #{code}"), theme::muted()));
    }
    lines.push(Line::from(meta));

    if !q.why.trim().is_empty() {
        lines.push(Line::from(""));
        lines.push(section_line("WHY"));
        push_md(&mut lines, &q.why, width, Style::default());
    }
    if !q.body.trim().is_empty() {
        lines.push(Line::from(""));
        lines.push(section_line("DETAILS"));
        push_md(&mut lines, &q.body, width, Style::default());
    }
    if !q.options.is_empty() {
        lines.push(Line::from(""));
        lines.push(section_line("OPTIONS"));
        for opt in &q.options {
            lines.push(Line::from(vec![
                Span::styled("  • ", Style::default().fg(Color::Cyan)),
                Span::raw(opt.clone()),
            ]));
        }
    }
    if let Some(pick) = &q.current_pick {
        lines.push(Line::from(""));
        lines.push(section_line("RECOMMENDED PICK"));
        let mut spans = vec![
            Span::styled("  → ", Style::default().fg(Color::Cyan)),
            Span::styled(
                pick.clone(),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        if let Some(s) = q.current_pick_sure {
            spans.push(Span::styled(format!(" ({s}% sure)"), sure_color(s)));
        }
        if let Some(by) = &q.current_pick_by {
            spans.push(Span::styled(
                format!(" by {}", snap.resolve_handle(&by.0)),
                theme::muted(),
            ));
        }
        lines.push(Line::from(spans));
    }
    append_pick_history(&mut lines, app, snap, q, width);
    if open {
        lines.push(Line::from(""));
        let mut actions = Vec::new();
        if q.current_pick.is_some() {
            actions.push(Span::styled(" y ", action_key_style(Color::Green)));
            actions.push(Span::raw(" Accept pick   "));
        }
        actions.push(Span::styled(" a ", action_key_style(Color::Yellow)));
        actions.push(Span::raw(" Answer   "));
        actions.push(Span::styled(" c ", action_key_style(Color::LightBlue)));
        actions.push(Span::raw(" Discuss"));
        lines.push(Line::from(actions));
    }
    if let Some(ans) = q.answer_summary.as_deref().filter(|s| !s.trim().is_empty()) {
        lines.push(Line::from(""));
        lines.push(section_line("ANSWER"));
        push_md(&mut lines, ans, width, Style::default().fg(Color::Green));
        if let Some(by) = &q.answered_by {
            lines.push(Line::from(Span::styled(
                format!("  — {}", snap.resolve_handle(&by.0)),
                theme::muted(),
            )));
        }
    }
    if let Some(reason) = q.retire_reason.as_deref().filter(|s| !s.trim().is_empty()) {
        lines.push(Line::from(""));
        lines.push(section_line("RETIRED"));
        push_text(&mut lines, reason, theme::muted());
    }
    append_entity_discussion(
        &mut lines,
        app,
        snap,
        &format!("question:{}", q.id.0),
        width,
    );
    lines
}

/// Every pick proposed for `q`, oldest first, once loaded (#162).
fn append_pick_history(
    lines: &mut Vec<Line<'static>>,
    app: &TuiApp,
    snap: &TuiSnapshot,
    q: &Question,
    width: usize,
) {
    let Some(entries) = app
        .pick_history
        .as_ref()
        .filter(|h| h.question_id == q.id.0)
        .and_then(|h| h.entries.as_ref())
        .filter(|e| !e.is_empty())
    else {
        return;
    };
    let now_ms = app.now_ms();
    lines.push(Line::from(""));
    lines.push(section_line(&format!("PICK HISTORY ({})", entries.len())));
    let mut sorted: Vec<_> = entries.iter().collect();
    sorted.sort_by_key(|e| e.created_at_ms);
    for e in sorted {
        let mut spans = vec![
            Span::styled(format!("  {:>3}% ", e.sure_pct), sure_color(e.sure_pct)),
            Span::styled(
                truncate(&collapse_whitespace(&e.pick_text), width.saturating_sub(30)),
                theme::text(),
            ),
        ];
        let by = e
            .principal_id
            .as_ref()
            .map(|p| format!(" — {}", snap.resolve_handle(&p.0)))
            .unwrap_or_default();
        spans.push(Span::styled(
            format!("{by} · {}", format_relative_time(now_ms, e.created_at_ms)),
            theme::muted(),
        ));
        lines.push(Line::from(spans));
        if let Some(why) = e.rationale.as_deref().filter(|r| !r.trim().is_empty()) {
            lines.push(Line::from(Span::styled(
                format!(
                    "        {}",
                    truncate(&collapse_whitespace(why), width.saturating_sub(8))
                ),
                theme::muted(),
            )));
        }
    }
}

fn append_entity_discussion(
    lines: &mut Vec<Line<'static>>,
    app: &TuiApp,
    snap: &TuiSnapshot,
    key: &str,
    width: usize,
) {
    lines.push(Line::from(""));
    if app.active_entity_key.as_deref() == Some(key) {
        lines.push(section_line(&format!(
            "DISCUSSION ({})",
            app.active_entity_messages.len()
        )));
        if app.active_entity_messages.is_empty() {
            lines.push(Line::from(Span::styled(
                "  No messages yet — press c to discuss.",
                theme::muted(),
            )));
        } else {
            lines.extend(message_lines(
                Some(snap),
                &app.active_entity_messages,
                app.now_ms(),
                width,
            ));
        }
    } else {
        lines.push(section_line("DISCUSSION"));
        lines.push(Line::from(Span::styled(
            format!("  {} Loading…", charts::spinner(app.now_ms())),
            theme::muted(),
        )));
    }
}

fn render_inbox_items(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    let (left, right, side_by_side) = split_main(area, 55);
    let focused = app.focus == FocusZone::MainList;
    let now_ms = app.now_ms();
    let (items, detail) = {
        let list = app.inbox_items_for_active_tier();
        let items: Vec<ListItem<'static>> = list
            .iter()
            .map(|i| ListItem::new(inbox_item_row(i, now_ms)))
            .collect();
        let detail = app
            .inbox_state
            .selected()
            .and_then(|idx| list.get(idx))
            .map(|item| {
                let width = usize::from(right.width.saturating_sub(2));
                inbox_item_detail(app.snapshot.as_ref(), item, now_ms, width)
            });
        (items, detail)
    };

    let pos = list_pos(app.inbox_state.selected(), items.len());
    let block = list_block(
        format!(" {} ", app.inbox_tier.label()),
        format!(" {} ", items.len()),
        pos,
        focused,
        left.width,
        side_by_side,
    );
    let inner = block.inner(left);
    frame.render_widget(block, left);
    app.register_click(left, ClickTarget::Pane(FocusZone::MainList));
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(""),
                Line::from(Span::styled(
                    "  ✓ All caught up.",
                    Style::default().fg(Color::Green),
                )),
            ]),
            inner,
        );
    } else {
        let len = items.len();
        frame.render_stateful_widget(
            List::new(items)
                .highlight_style(theme::selection(focused))
                .highlight_symbol("▸ "),
            inner,
            &mut app.inbox_state,
        );
        let offset = app.inbox_state.offset();
        defer_scrollbar(app, left.right() - 1, inner, len, offset, focused);
        register_list_rows(
            app,
            inner,
            offset,
            len,
            |_| true,
            ClickTarget::SelectListRow,
        );
    }

    let detail_focused = app.focus == FocusZone::MainSecondary;
    let hints: &[(&str, &str)] = if app.inbox_tier == InboxTierTab::Background {
        &[("y", "acknowledge")]
    } else {
        &[("y", "acknowledge"), ("c", "reply")]
    };
    let block = theme::panel(" Item ".to_string(), detail_focused)
        .title_bottom(theme::hints_line(hints, detail_focused));
    let inner = block.inner(right);
    let wall = capture_wall(frame, right, side_by_side);
    frame.render_widget(block, right);
    join_wall(frame, wall, focused || detail_focused);
    app.register_click(right, ClickTarget::SelectSecondaryRow(0));
    let target = app.active_inline_reply_target();
    let (body_area, dock_area) = split_with_inline_composer(inner, app, target.as_ref());
    let lines = detail.unwrap_or_else(|| {
        vec![Line::from(Span::styled(
            "  Select an item.",
            theme::muted(),
        ))]
    });
    render_detail_body(frame, app, right, body_area, lines, detail_focused);
    if let (Some(dock), Some(t)) = (dock_area, target.as_ref()) {
        render_inline_composer(frame, app, dock, t);
    }
}

fn inbox_kind_label(kind: &str) -> (&'static str, Color) {
    match kind {
        "message.mention" => ("@mention", Color::Red),
        "thread.reply" => ("reply", Color::LightBlue),
        "question.asked" => ("question", Color::Yellow),
        "patrol_digest" => ("patrol", Color::Gray),
        k if k.starts_with("gate") => ("gate", Color::Magenta),
        k if k.starts_with("approval") => ("approval", Color::Yellow),
        k if k.starts_with("task") => ("task", Color::Cyan),
        _ => ("update", Color::Gray),
    }
}

fn payload_str<'a>(item: &'a InboxItem, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| item.payload.get(*k).and_then(|v| v.as_str()))
        .filter(|s| !s.trim().is_empty())
}

fn inbox_item_row(item: &InboxItem, now_ms: i64) -> Line<'static> {
    let (label, color) = inbox_kind_label(&item.kind);
    let mut spans = vec![
        Span::styled(
            format!("{:>4} ", format_relative_time(now_ms, item.created_at_ms)),
            theme::muted(),
        ),
        Span::styled(
            format!("{label:<9}"),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(room) = payload_str(item, &["room_slug"]) {
        spans.push(Span::styled(
            format!("#{room} "),
            Style::default().fg(Color::LightBlue),
        ));
    }
    if let Some(title) = payload_str(item, &["thread_title", "code", "title"]) {
        spans.push(Span::styled(
            format!("{} ", truncate(&collapse_whitespace(title), 40)),
            theme::text().add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(author) = payload_str(item, &["author_handle", "asked_by_handle"]) {
        spans.push(Span::styled(
            format!("@{}: ", author.trim_start_matches('@')),
            Style::default().fg(Color::Cyan),
        ));
    }
    if let Some(body) = payload_str(item, &["body", "title", "why", "summary"]) {
        spans.push(Span::raw(collapse_whitespace(body)));
    }
    if item.read_at_ms.is_none() {
        spans.insert(0, Span::styled("● ", Style::default().fg(Color::LightBlue)));
    } else {
        spans.insert(0, Span::raw("  "));
    }
    Line::from(spans)
}

fn inbox_item_detail(
    snap: Option<&TuiSnapshot>,
    item: &InboxItem,
    now_ms: i64,
    width: usize,
) -> Vec<Line<'static>> {
    let (label, color) = inbox_kind_label(&item.kind);
    let mut lines = vec![
        Line::from(vec![
            Span::styled(format!(" {label} "), theme::badge(color)),
            Span::styled(
                format!(
                    "  {} · {} ago",
                    item.kind,
                    format_relative_time(now_ms, item.created_at_ms)
                ),
                theme::muted(),
            ),
        ]),
        Line::from(""),
    ];
    if let Some(room) = payload_str(item, &["room_slug"]) {
        lines.push(kv_line("Room", format!("#{room}"), Color::LightBlue));
    }
    if let Some(t) = payload_str(item, &["thread_title"]) {
        lines.push(kv_line("Thread", t.to_string(), theme::palette().text));
    }
    if let Some(code) = payload_str(item, &["code"]) {
        lines.push(kv_line("Item", code.to_string(), Color::Yellow));
    }
    if let Some(a) = payload_str(item, &["author_handle", "asked_by_handle"]) {
        lines.push(kv_line(
            "From",
            format!("@{}", a.trim_start_matches('@')),
            Color::Cyan,
        ));
    } else if let Some(a) = payload_str(item, &["author_principal_id", "asked_by"])
        && let Some(s) = snap
    {
        lines.push(kv_line("From", s.resolve_handle(a), Color::Cyan));
    }
    let mut body_shown = false;
    for key in ["title", "why", "body", "summary"] {
        if let Some(text) = payload_str(item, &[key]) {
            lines.push(Line::from(""));
            push_md(&mut lines, text, width, Style::default());
            body_shown = true;
        }
    }
    if let Some(pick) = payload_str(item, &["current_pick"]) {
        lines.push(kv_line("Pick", pick.to_string(), Color::Cyan));
    }
    if !body_shown && !item.payload.is_null() {
        lines.push(Line::from(""));
        lines.push(section_line("PAYLOAD"));
        let pretty = serde_json::to_string_pretty(&item.payload).unwrap_or_default();
        push_text(&mut lines, &pretty, theme::muted());
    }
    lines
}

// ---------------------------------------------------------------------------
// 4. Rooms & Threads
// ---------------------------------------------------------------------------

/// Unacked chat inbox items (`thread.reply` / `message.mention`) per thread id — mirrors Web UI.
fn unread_by_thread(snap: &TuiSnapshot) -> HashMap<String, usize> {
    let mut out: HashMap<String, usize> = HashMap::new();
    for item in snap
        .inbox
        .blocking
        .iter()
        .chain(snap.inbox.ready_fyi.iter())
        .chain(snap.inbox.background.iter())
    {
        if item.acked_at_ms.is_some()
            || !matches!(item.kind.as_str(), "thread.reply" | "message.mention")
        {
            continue;
        }
        if let Some(tid) = &item.thread_id {
            *out.entry(tid.0.clone()).or_default() += 1;
        }
    }
    out
}

fn total_unread(snap: &TuiSnapshot) -> usize {
    unread_by_thread(snap).values().sum()
}

fn unread_by_room(
    snap: &TuiSnapshot,
    by_thread: &HashMap<String, usize>,
) -> HashMap<String, usize> {
    let mut out: HashMap<String, usize> = HashMap::new();
    for th in &snap.threads {
        let Some(n) = by_thread.get(&th.id.0) else {
            continue;
        };
        let rid = th
            .room_id
            .as_ref()
            .map_or_else(|| ENTITY_THREADS_VIRTUAL_ID.to_string(), |r| r.0.clone());
        *out.entry(rid).or_default() += n;
    }
    out
}

fn thread_display_title(snap: &TuiSnapshot, th: &Thread) -> String {
    if !th.title.trim().is_empty() {
        return th.title.clone();
    }
    match (th.entity_kind, th.entity_id.as_deref()) {
        (Some(kind), Some(eid)) => {
            let code = match kind {
                estado_core::domain::EntityKind::Task => snap
                    .tasks
                    .iter()
                    .find(|t| t.id.0 == eid)
                    .map(|t| format!("Task #{} {}", t.code, t.title)),
                estado_core::domain::EntityKind::Question => snap
                    .questions
                    .iter()
                    .find(|q| q.id.0 == eid)
                    .map(|q| format!("{} {}", q.code(), q.title)),
                estado_core::domain::EntityKind::Decision => snap
                    .decisions
                    .iter()
                    .find(|d| d.id.0 == eid)
                    .map(|d| format!("{} {}", d.code(), d.title)),
                estado_core::domain::EntityKind::Epic => snap
                    .epics
                    .iter()
                    .find(|e| e.id.0 == eid)
                    .map(|e| format!("{} {}", e.code(), e.title)),
                estado_core::domain::EntityKind::Milestone => snap
                    .milestones
                    .iter()
                    .find(|m| m.id.0 == eid)
                    .map(|m| format!("{} {}", m.code(), m.title)),
                estado_core::domain::EntityKind::Artifact => snap
                    .artifacts
                    .iter()
                    .find(|a| a.artifact.id.0 == eid)
                    .map(|a| format!("{} {}", a.code(), a.artifact.title)),
            };
            code.unwrap_or_else(|| format!("{} {eid}", kind.as_str()))
        }
        _ => "(untitled thread)".to_string(),
    }
}

fn render_rooms(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    let three_col = area.width >= ROOMS_THREE_COL_MIN_WIDTH;
    let (rooms_area, threads_area, messages_area) = if three_col {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(22),
                Constraint::Percentage(34),
                Constraint::Min(30),
            ])
            .split(area);
        (cols[0], share_wall(cols[1]), share_wall(cols[2]))
    } else {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
            .split(area);
        let left = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Percentage(40), Constraint::Percentage(60)])
            .split(cols[0]);
        (left[0], share_row(left[1]), share_wall(cols[1]))
    };

    let now_ms = app.now_ms();
    let entries = app.room_entries();
    let room_idx = app.room_idx.min(entries.len().saturating_sub(1));
    let (room_unread, thread_rows, thread_len, selected_thread_title) = {
        let Some(snap) = app.snapshot.as_ref() else {
            return;
        };
        let by_thread = unread_by_thread(snap);
        let room_unread = unread_by_room(snap, &by_thread);
        let threads = app.visible_threads();
        let thread_rows: Vec<ListItem<'static>> = threads
            .iter()
            .map(|th| {
                let unread = by_thread.get(&th.id.0).copied().unwrap_or(0);
                ListItem::new(thread_row(snap, th, unread, now_ms))
            })
            .collect();
        let sel_title = app
            .selected_thread()
            .map(|th| thread_display_title(snap, th));
        (room_unread, thread_rows, threads.len(), sel_title)
    };

    // Rooms column: real rooms, then a divider, then the virtual "Tasks & Items" room (#164).
    let rooms_focused = app.focus == FocusZone::RoomsList;
    let room_pos = list_pos(Some(room_idx), entries.len());
    // Stacked over Threads (2 columns) the bottom border is Threads' titled top: the footer
    // still lists `N`, and the `idx/total` counter moves up into the top border.
    let block = if three_col {
        with_list_footer(
            theme::panel_with_meta(
                " Rooms ".into(),
                format!(" {} ", entries.len()),
                rooms_focused,
                rooms_area.width,
            ),
            &[("N", "new room")],
            room_pos,
            rooms_focused,
        )
    } else {
        let meta = room_pos.map_or_else(String::new, |(i, n)| format!(" {i}/{n} "));
        theme::panel_with_meta(" Rooms ".into(), meta, rooms_focused, rooms_area.width)
    };
    let inner = block.inner(rooms_area);
    frame.render_widget(block, rooms_area);
    app.register_click(rooms_area, ClickTarget::Pane(FocusZone::RoomsList));
    // Display rows: `Some(entry index)` for a room, `None` for the divider line.
    let mut rows: Vec<Option<usize>> = Vec::with_capacity(entries.len() + 1);
    for (i, (rid, _, _)) in entries.iter().enumerate() {
        if rid == ENTITY_THREADS_VIRTUAL_ID && i > 0 {
            rows.push(None);
        }
        rows.push(Some(i));
    }
    let sel_row = rows.iter().position(|r| *r == Some(room_idx)).unwrap_or(0);
    let visible = inner.height as usize;
    let start = if sel_row >= visible && visible > 0 {
        sel_row + 1 - visible
    } else {
        0
    };
    for (row, slot) in rows.iter().skip(start).take(visible).enumerate() {
        let r = row_rect(inner, row as u16);
        let Some(i) = *slot else {
            frame.render_widget(
                Paragraph::new(Span::styled(
                    "─".repeat(inner.width as usize),
                    theme::muted(),
                )),
                r,
            );
            continue;
        };
        let (rid, label, watched) = &entries[i];
        let active = i == room_idx;
        let unread = room_unread.get(rid).copied().unwrap_or(0);
        let base = if active && rooms_focused {
            theme::selection(true)
        } else if active {
            theme::active_item()
        } else if rid == ENTITY_THREADS_VIRTUAL_ID {
            theme::secondary().add_modifier(Modifier::ITALIC)
        } else {
            theme::text()
        };
        let badge = if unread > 0 {
            format!(" {unread} ")
        } else {
            String::new()
        };
        let watch = if *watched { " ◎" } else { "" };
        let label_w = (inner.width as usize)
            .saturating_sub(badge.chars().count() + watch.chars().count() + 2);
        let line = Line::from(vec![
            Span::styled(if active { "▸ " } else { "  " }, base),
            Span::styled(pad_right(&truncate(label, label_w), label_w), base),
            Span::styled(watch, if active { base } else { theme::muted() }),
            Span::styled(badge, theme::badge(Color::LightBlue)),
        ]);
        frame.render_widget(Paragraph::new(line), r);
        app.register_click(r, ClickTarget::SelectRoom(i));
    }
    defer_scrollbar(
        app,
        rooms_area.right() - 1,
        inner,
        rows.len(),
        start,
        rooms_focused,
    );

    // Threads column
    let room_label = entries
        .get(room_idx)
        .map_or_else(String::new, |(_, l, _)| l.clone());
    let focused = app.focus == FocusZone::MainList;
    let virtual_room = entries
        .get(room_idx)
        .is_some_and(|(id, _, _)| id == ENTITY_THREADS_VIRTUAL_ID);
    let hints: &[(&str, &str)] = if virtual_room {
        &[]
    } else {
        &[("n", "new thread")]
    };
    let block = with_list_footer(
        theme::panel_with_meta(
            format!(" {room_label} "),
            format!(" {thread_len} threads "),
            focused,
            threads_area.width,
        ),
        hints,
        list_pos(app.thread_state.selected(), thread_len),
        focused,
    );
    let inner = block.inner(threads_area);
    app.register_click(threads_area, ClickTarget::Pane(FocusZone::MainList));
    // Rooms and Threads share a wall: a column side by side, a row when stacked.
    let rooms_wall = capture_wall(frame, threads_area, three_col);
    frame.render_widget(block, threads_area);
    join_wall(frame, rooms_wall, rooms_focused || focused);
    if thread_rows.is_empty() {
        let empty = if virtual_room {
            "  No task or question discussions yet."
        } else {
            "  No threads yet: press n to start one."
        };
        frame.render_widget(Paragraph::new(Span::styled(empty, theme::muted())), inner);
    } else {
        frame.render_stateful_widget(
            List::new(thread_rows)
                .highlight_style(theme::selection(focused))
                .highlight_symbol("▸ "),
            inner,
            &mut app.thread_state,
        );
        let offset = app.thread_state.offset();
        defer_scrollbar(
            app,
            threads_area.right() - 1,
            inner,
            thread_len,
            offset,
            focused,
        );
        register_list_rows(
            app,
            inner,
            offset,
            thread_len,
            |_| true,
            ClickTarget::SelectThread,
        );
    }

    // Messages column
    let title = selected_thread_title.map_or_else(
        || " Messages ".to_string(),
        |t| {
            format!(
                " {} ",
                truncate(&t, messages_area.width.saturating_sub(4) as usize)
            )
        },
    );
    let messages_focused = app.focus == FocusZone::MainSecondary;
    let keys: &[(&str, &str)] = if messages_focused {
        &[("↑/↓", "scroll"), ("Enter", "reply"), ("Esc", "back")]
    } else {
        &[("Enter", "open"), ("c", "reply")]
    };
    let block = theme::panel(title, messages_focused)
        .title_bottom(theme::hints_line(keys, messages_focused));
    let inner = block.inner(messages_area);
    // Messages share the wall with Threads (3 columns) or with the Rooms/Threads stack.
    let walls: Vec<(theme::SharedWall, bool)> = if three_col {
        vec![(capture_wall(frame, messages_area, true), focused)]
    } else {
        let column = |r: Rect| Rect {
            x: messages_area.x,
            width: 1,
            ..r
        };
        vec![
            (capture_wall(frame, column(rooms_area), true), rooms_focused),
            (capture_wall(frame, column(threads_area), true), focused),
        ]
    };
    frame.render_widget(block, messages_area);
    for (wall, left_focused) in walls {
        join_wall(frame, wall, left_focused || messages_focused);
    }
    app.register_click(messages_area, ClickTarget::SelectSecondaryRow(0));
    if inner.height < 2 {
        return;
    }
    let Some(snap) = app.snapshot.as_ref() else {
        return;
    };
    let Some(thread) = app.selected_thread() else {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "  Select a thread to read it.",
                theme::muted(),
            )),
            inner,
        );
        return;
    };
    let loaded = app.active_thread_id.as_deref() == Some(thread.id.0.as_str());
    let target = InlineReplyTarget::Thread {
        thread_id: thread.id.0.clone(),
        label: thread_display_title(snap, thread),
    };

    // Subscribers strip
    let mut strip = vec![Span::styled(" ", theme::muted())];
    if loaded && !app.active_thread_subs.is_empty() {
        strip.push(Span::styled("Subscribed: ", theme::muted()));
        for (i, sub) in app.active_thread_subs.iter().enumerate() {
            if i > 0 {
                strip.push(Span::styled(" · ", theme::muted()));
            }
            let pid = &sub.principal_id.0;
            let muted = sub.state == SubscriptionState::Muted;
            let icon = if snap.is_agent_principal(pid) {
                "🤖 "
            } else {
                ""
            };
            strip.push(Span::styled(
                format!("{icon}{}", snap.resolve_handle(pid)),
                if muted {
                    theme::muted().add_modifier(Modifier::CROSSED_OUT)
                } else {
                    theme::secondary()
                },
            ));
        }
    } else if thread.status != ThreadStatus::Open {
        strip.push(Span::styled(
            format!("[{}]", thread.status.as_str()),
            theme::muted(),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(strip)), row_rect(inner, 0));

    let body = Rect::new(inner.x, inner.y + 1, inner.width, inner.height - 1);
    let (content, dock_area) = split_with_inline_composer(body, app, Some(&target));
    let lines = if !loaded {
        note_lines(&format!("  {} Loading messages…", charts::spinner(now_ms)))
    } else if app.active_thread_messages.is_empty() {
        note_lines("  No messages yet — press c to post one.")
    } else {
        chat_lines(
            Some(snap),
            &app.active_thread_messages,
            now_ms,
            content.width as usize,
        )
    };
    let msgs = app.active_thread_messages.len();
    let key = target.key();
    let chat = (loaded && msgs > 0).then_some((key.as_str(), msgs));
    render_chat_body(frame, app, messages_area, content, chat, lines);
    if let Some(dock) = dock_area {
        render_inline_composer(frame, app, dock, &target);
    }
}

/// Split a thread/inspector content area into `(messages_area, Some(composer_dock))` (#149).
/// Single-line by default (3 rows); expands cleanly when multiline mode is active.
fn split_with_inline_composer(
    area: Rect,
    app: &TuiApp,
    target: Option<&InlineReplyTarget>,
) -> (Rect, Option<Rect>) {
    let Some(t) = target else {
        return (area, None);
    };
    if area.height < 6 || area.width < 12 {
        return (area, None);
    }
    let dock_h = if app.inline_composer.focused && app.inline_composer.multiline {
        let draft = app.inline_composer.draft(&t.key());
        let line_count = draft.split('\n').count().max(2) as u16;
        (line_count + 2).clamp(5, 8).min(area.height / 2).max(4)
    } else {
        3
    };
    let parts = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(2), Constraint::Length(dock_h)])
        .split(area);
    (parts[0], Some(parts[1]))
}

/// Render the docked reply box at the bottom of a thread/discussion pane (#149). While focused it
/// asks for the real terminal cursor at the caret (#158); while sending it is read-only.
fn render_inline_composer(
    frame: &mut Frame<'_>,
    app: &mut TuiApp,
    area: Rect,
    target: &InlineReplyTarget,
) {
    app.inline_dock_drawn = true;
    let key = target.key();
    let focused = app.inline_composer.focused;
    let multiline = app.inline_composer.multiline;
    let input = app.inline_composer.input(&key).cloned().unwrap_or_default();
    let sending = app.reply_sending(&key);
    let error = app.inline_composer.error_for(&key).map(str::to_string);
    let editing = focused && !sending;

    let mode_label = if multiline {
        " [Multiline] "
    } else {
        " [1-line] "
    };
    let mode_style = if multiline {
        theme::badge(Color::Yellow)
    } else if focused {
        Style::default().fg(Color::Cyan)
    } else {
        theme::muted()
    };

    let border_style = if error.is_some() && !sending {
        theme::fg(theme::palette().danger)
    } else if focused {
        theme::accent()
    } else if !input.is_empty() {
        theme::fg(theme::palette().warning)
    } else {
        theme::muted()
    };
    let title_w = (area.width as usize).saturating_sub(mode_label.len() + 6);
    let (title, title_style) = if sending {
        (
            format!(" {} Sending… ", charts::spinner(app.now_ms())),
            theme::bold(theme::palette().warning),
        )
    } else if let Some(err) = &error {
        (
            format!(" ⚠ {} ", truncate(err, title_w.saturating_sub(4))),
            theme::bold(theme::palette().danger),
        )
    } else if focused {
        (
            format!(
                " Reply to {} ",
                truncate(target.label(), title_w.saturating_sub(10))
            ),
            theme::bold(theme::palette().accent),
        )
    } else if !input.is_empty() {
        (" Draft (c · click) ".to_string(), theme::muted())
    } else {
        (" Reply (c · click) ".to_string(), theme::muted())
    };

    let block = Block::default()
        .title(Span::styled(title, title_style))
        .title(Line::from(Span::styled(mode_label, mode_style)).alignment(Alignment::Right))
        // #157: one separator line inside the host pane instead of a nested box.
        .borders(Borders::TOP)
        .border_type(BorderType::Rounded)
        .border_style(border_style);
    let mut inner = block.inner(area);
    frame.render_widget(block, area);
    if focused && inner.height >= 2 {
        let hint = if multiline {
            " Ctrl+S send · Enter newline · Ctrl+O 1-line · Esc close "
        } else {
            " Enter send · Alt+Enter newline · Ctrl+O multiline · Esc close "
        };
        inner.height -= 1;
        frame.render_widget(
            Paragraph::new(Span::styled(hint, theme::muted())),
            Rect::new(inner.x, inner.y + inner.height, inner.width, 1),
        );
    }
    app.register_click(area, ClickTarget::FocusInlineComposer);
    let badge_w = mode_label.chars().count() as u16;
    if area.width > badge_w + 2 {
        let badge_rect = Rect::new(
            area.x + area.width.saturating_sub(badge_w),
            area.y,
            badge_w,
            1,
        );
        app.register_click(badge_rect, ClickTarget::ToggleInlineMultiline);
    }

    if inner.width == 0 || inner.height == 0 {
        return;
    }

    if input.is_empty() && !focused {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(" › ", theme::muted()),
                Span::styled("Write a reply… (@mentions supported)", theme::muted()),
            ])),
            inner,
        );
        return;
    }

    let text_style = if editing {
        theme::text()
    } else {
        theme::secondary()
    };
    let caret = if !multiline {
        // One row, scrolled horizontally around the cursor.
        let prefix = " › ";
        let prefix_w = prefix.chars().count() as u16;
        let view = input.single_line_view(inner.width.saturating_sub(prefix_w).max(1));
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(
                    prefix,
                    if focused {
                        theme::accent()
                    } else {
                        theme::muted()
                    }
                    .add_modifier(Modifier::BOLD),
                ),
                Span::styled(view.text, text_style),
            ])),
            inner,
        );
        (inner.x + prefix_w + view.cursor_col, inner.y)
    } else {
        // Wrapped rows, scrolled so the cursor's row stays in view.
        let view = input.wrapped_view(inner.width);
        let scroll = (view.cursor_row + 1).saturating_sub(inner.height as usize);
        let lines: Vec<Line<'static>> = view
            .rows
            .into_iter()
            .skip(scroll)
            .map(|row| Line::from(Span::styled(row, text_style)))
            .collect();
        frame.render_widget(Paragraph::new(lines), inner);
        let row = u16::try_from(view.cursor_row - scroll).unwrap_or(0);
        (inner.x + view.cursor_col, inner.y + row)
    };
    if editing {
        // Keep the caret inside the box even on degenerate sizes.
        let x = caret.0.min(inner.x + inner.width.saturating_sub(1));
        let y = caret.1.min(inner.y + inner.height.saturating_sub(1));
        app.text_cursor = Some((x, y));
        if let Some(popup) = app.mention_popup() {
            let typed = u16::try_from(input.cursor().saturating_sub(popup.start)).unwrap_or(0);
            render_mention_popup(frame, app, area, x.saturating_sub(typed), &popup);
        }
    }
}

/// The `@mention` list (#161): a small box right above the reply box, starting under the `@`,
/// the chosen handle on the selection bar. Rows are clickable.
fn render_mention_popup(
    frame: &mut Frame<'_>,
    app: &mut TuiApp,
    dock: Rect,
    anchor_x: u16,
    popup: &MentionPopup,
) {
    let widest = popup
        .candidates
        .iter()
        .map(|h| str_width(h) + 5)
        .max()
        .unwrap_or(0);
    let w = u16::try_from(widest)
        .unwrap_or(u16::MAX)
        .max(16)
        .min(dock.width);
    let rows = u16::try_from(popup.candidates.len()).unwrap_or(u16::MAX);
    let h = (rows + 2).min(dock.y);
    if h < 3 || w < 6 {
        return;
    }
    let x = anchor_x.clamp(dock.x, dock.right() - w);
    let rect = Rect::new(x, dock.y - h, w, h);
    frame.render_widget(Clear, rect);
    let block = Block::default()
        .title(Span::styled(" @mention ", theme::muted()))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::accent());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    for (i, handle) in popup.candidates.iter().enumerate() {
        let Ok(row) = u16::try_from(i) else { break };
        if row >= inner.height {
            break;
        }
        let r = row_rect(inner, row);
        let style = if i == popup.selected {
            theme::selection(true)
        } else {
            theme::text()
        };
        let text = pad_right(&format!(" @{handle}"), usize::from(inner.width));
        frame.render_widget(Paragraph::new(Span::styled(text, style)), r);
        app.register_click(r, ClickTarget::MentionCandidate(i));
    }
}

fn thread_row(snap: &TuiSnapshot, th: &Thread, unread: usize, now_ms: i64) -> Line<'static> {
    let ts = th.last_message_at_ms.unwrap_or(th.created_at_ms);
    let title = thread_display_title(snap, th);
    let style = match th.status {
        ThreadStatus::Open if unread > 0 => theme::text().add_modifier(Modifier::BOLD),
        ThreadStatus::Open => theme::text(),
        _ => theme::muted(),
    };
    let mut spans = vec![
        Span::styled(
            if unread > 0 { "● " } else { "  " },
            Style::default().fg(Color::LightBlue),
        ),
        Span::styled(
            format!("{:>4} ", format_relative_time(now_ms, ts)),
            theme::muted(),
        ),
    ];
    if th.status == ThreadStatus::Resolved {
        spans.push(Span::styled("✓ ", Style::default().fg(Color::Green)));
    }
    spans.push(Span::styled(title, style));
    if unread > 0 {
        spans.push(Span::styled(
            format!(" ({unread})"),
            Style::default()
                .fg(Color::LightBlue)
                .add_modifier(Modifier::BOLD),
        ));
    }
    Line::from(spans)
}

// ---------------------------------------------------------------------------
// 5. Decisions
// ---------------------------------------------------------------------------

fn render_decisions(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    let (left, right, side_by_side) = split_main(area, 45);
    let focused = app.focus == FocusZone::MainList;
    let items: Vec<ListItem<'static>> = app
        .visible_decisions()
        .iter()
        .map(|d| ListItem::new(decision_row(d)))
        .collect();
    let filter = if app.show_all { "all" } else { "active" };
    let block = list_block(
        " Decisions ".into(),
        format!(" {} [{filter}] ", items.len()),
        list_pos(app.decision_state.selected(), items.len()),
        focused,
        left.width,
        side_by_side,
    );
    let inner = block.inner(left);
    frame.render_widget(block, left);
    app.register_click(left, ClickTarget::Pane(FocusZone::MainList));
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled("  No decisions recorded yet.", theme::muted())),
            inner,
        );
    } else {
        let len = items.len();
        frame.render_stateful_widget(
            List::new(items)
                .highlight_style(theme::selection(focused))
                .highlight_symbol("▸ "),
            inner,
            &mut app.decision_state,
        );
        let offset = app.decision_state.offset();
        defer_scrollbar(app, left.right() - 1, inner, len, offset, focused);
        register_list_rows(
            app,
            inner,
            offset,
            len,
            |_| true,
            ClickTarget::SelectListRow,
        );
    }

    let detail_focused = app.focus == FocusZone::MainSecondary;
    let block =
        theme::panel(" Decision ".to_string(), detail_focused).title_bottom(theme::hints_line(
            &[("→", "focus"), ("j/k", "scroll"), ("c", "discuss")],
            detail_focused,
        ));
    let inner = block.inner(right);
    let wall = capture_wall(frame, right, side_by_side);
    frame.render_widget(block, right);
    join_wall(frame, wall, focused || detail_focused);
    app.register_click(right, ClickTarget::SelectSecondaryRow(0));
    let Some(snap) = app.snapshot.as_ref() else {
        return;
    };
    let target = app.selected_decision().map(|d| InlineReplyTarget::Entity {
        entity_kind: estado_core::domain::EntityKind::Decision,
        entity_id: d.id.0.clone(),
        label: format!("D{}", d.num),
    });
    let (body_area, dock_area) = split_with_inline_composer(inner, app, target.as_ref());
    let lines = match app.selected_decision() {
        Some(d) => decision_detail_lines(app, snap, d, body_area.width as usize),
        None => vec![Line::from(Span::styled(
            "  Select a decision.",
            theme::muted(),
        ))],
    };
    render_detail_body(frame, app, right, body_area, lines, detail_focused);
    if let (Some(dock), Some(t)) = (dock_area, target.as_ref()) {
        render_inline_composer(frame, app, dock, t);
    }
}

fn decision_row(d: &Decision) -> Line<'static> {
    let color = decision_status_color(d.status);
    let faded = matches!(
        d.status,
        DecisionStatus::Superseded | DecisionStatus::Rejected
    );
    Line::from(vec![
        Span::styled(
            format!("{:<5}", d.code()),
            if faded {
                theme::muted()
            } else {
                theme::fg(theme::palette().special)
            }
            .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("{:<11}", d.status.as_str()), color),
        Span::styled(
            d.title.clone(),
            if faded { theme::muted() } else { theme::text() },
        ),
    ])
}

fn decision_detail_lines(
    app: &TuiApp,
    snap: &TuiSnapshot,
    d: &Decision,
    width: usize,
) -> Vec<Line<'static>> {
    let now_ms = app.now_ms();
    let mut lines = vec![Line::from(vec![
        Span::styled(
            format!("{} ", d.code()),
            Style::default()
                .fg(Color::Magenta)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(d.title.clone(), theme::text().add_modifier(Modifier::BOLD)),
    ])];
    let mut meta = vec![Span::styled(
        d.status.as_str().to_uppercase(),
        decision_status_color(d.status).add_modifier(Modifier::BOLD),
    )];
    if let Some(by) = &d.decided_by {
        meta.push(Span::styled(
            format!(" · by {}", snap.resolve_handle(&by.0)),
            theme::muted(),
        ));
    }
    meta.push(Span::styled(
        format!(" · {} ago", format_relative_time(now_ms, d.created_at_ms)),
        theme::muted(),
    ));
    lines.push(Line::from(meta));
    if let Some(qid) = &d.question_id
        && let Some(q) = snap.questions.iter().find(|q| &q.id == qid)
    {
        lines.push(kv_line(
            "Resolves",
            format!("{} {}", q.code(), q.title),
            Color::Yellow,
        ));
    }
    if let Some(tid) = &d.task_id
        && let Some(code) = task_code(snap, tid)
    {
        lines.push(kv_line("Task", format!("#{code}"), Color::Cyan));
    }
    if let Some(eid) = &d.epic_id
        && let Some(e) = snap.epics.iter().find(|e| &e.id == eid)
    {
        lines.push(kv_line(
            "Epic",
            format!("{} {}", e.code(), e.title),
            Color::Magenta,
        ));
    }
    if let Some(sup) = &d.superseded_by_decision_id {
        let label = snap
            .decisions
            .iter()
            .find(|x| &x.id == sup)
            .map_or_else(|| sup.0.clone(), |x| format!("{} {}", x.code(), x.title));
        lines.push(kv_line("Superseded by", label, Color::Yellow));
    }
    if !d.body.trim().is_empty() {
        lines.push(Line::from(""));
        lines.push(section_line("RATIONALE"));
        push_md(&mut lines, &d.body, width, Style::default());
    }
    if !d.alternatives.is_empty() {
        lines.push(Line::from(""));
        lines.push(section_line("ALTERNATIVES NOT TAKEN"));
        for alt in &d.alternatives {
            let (opt, why) = match alt.split_once(':') {
                Some((o, w)) => (o.trim().to_string(), Some(w.trim().to_string())),
                None => (alt.trim().to_string(), None),
            };
            let mut spans = vec![
                Span::styled("  ✗ ", theme::muted()),
                Span::styled(opt, Style::default().add_modifier(Modifier::BOLD)),
            ];
            if let Some(w) = why {
                spans.push(Span::styled(format!(" — {w}"), theme::secondary()));
            }
            lines.push(Line::from(spans));
        }
    }
    append_entity_discussion(
        &mut lines,
        app,
        snap,
        &format!("decision:{}", d.id.0),
        width,
    );
    lines
}

// ---------------------------------------------------------------------------
// View 8: Artifacts (#155)
// ---------------------------------------------------------------------------

fn artifact_status_color(status: estado_core::domain::ArtifactStatus) -> Style {
    use estado_core::domain::ArtifactStatus;
    match status {
        ArtifactStatus::Approved => theme::fg(theme::palette().success),
        ArtifactStatus::InReview => theme::fg(theme::palette().warning),
        ArtifactStatus::Draft => theme::fg(theme::palette().accent),
        ArtifactStatus::Superseded | ArtifactStatus::Archived => theme::muted(),
    }
}

fn render_artifacts(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    let (left, right, side_by_side) = split_main(area, 42);
    let focused = app.focus == FocusZone::MainList;
    let items: Vec<ListItem<'static>> = app
        .visible_artifacts()
        .iter()
        .map(|a| ListItem::new(artifact_row(a)))
        .collect();
    let scope = if app.show_all { "all" } else { "active" };
    let kind_lbl = app.artifact_kind_filter.label();
    let block = list_block(
        " Artifacts ".into(),
        format!(" {} [{kind_lbl} · {scope}] ", items.len()),
        list_pos(app.artifact_state.selected(), items.len()),
        focused,
        left.width,
        side_by_side,
    );
    let inner = block.inner(left);
    frame.render_widget(block, left);
    app.register_click(left, ClickTarget::Pane(FocusZone::MainList));
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled(
                "  No artifacts yet (`estado artifact add ...`).",
                theme::muted(),
            )),
            inner,
        );
    } else {
        let len = items.len();
        frame.render_stateful_widget(
            List::new(items)
                .highlight_style(theme::selection(focused))
                .highlight_symbol("▸ "),
            inner,
            &mut app.artifact_state,
        );
        let offset = app.artifact_state.offset();
        defer_scrollbar(app, left.right() - 1, inner, len, offset, focused);
        register_list_rows(
            app,
            inner,
            offset,
            len,
            |_| true,
            ClickTarget::SelectListRow,
        );
    }

    let detail_focused = app.focus == FocusZone::MainSecondary;
    let block =
        theme::panel(" Artifact ".to_string(), detail_focused).title_bottom(theme::hints_line(
            &[
                ("→", "focus"),
                ("j/k", "scroll"),
                ("y", "approve"),
                ("c", "discuss"),
            ],
            detail_focused,
        ));
    let inner = block.inner(right);
    let wall = capture_wall(frame, right, side_by_side);
    frame.render_widget(block, right);
    join_wall(frame, wall, focused || detail_focused);
    app.register_click(right, ClickTarget::SelectSecondaryRow(0));
    let Some(snap) = app.snapshot.as_ref() else {
        return;
    };
    let target = app.selected_artifact().map(|a| InlineReplyTarget::Entity {
        entity_kind: estado_core::domain::EntityKind::Artifact,
        entity_id: a.artifact.id.0.clone(),
        label: a.code(),
    });
    let (body_area, dock_area) = split_with_inline_composer(inner, app, target.as_ref());
    let lines = match app.selected_artifact() {
        Some(a) => artifact_detail_lines(app, snap, a, body_area.width as usize),
        None => vec![Line::from(Span::styled(
            "  Select an artifact.",
            theme::muted(),
        ))],
    };
    render_detail_body(frame, app, right, body_area, lines, detail_focused);
    if let (Some(dock), Some(t)) = (dock_area, target.as_ref()) {
        render_inline_composer(frame, app, dock, t);
    }
}

fn artifact_row(a: &super::state::TuiArtifactWire) -> Line<'static> {
    use estado_core::domain::ArtifactStatus;
    let status_style = artifact_status_color(a.artifact.status);
    let faded = matches!(
        a.artifact.status,
        ArtifactStatus::Superseded | ArtifactStatus::Archived
    );
    let icon = match a.artifact.status {
        ArtifactStatus::Approved => "✓",
        ArtifactStatus::InReview => "◉",
        ArtifactStatus::Draft => "○",
        ArtifactStatus::Superseded => "↪",
        ArtifactStatus::Archived => "×",
    };
    Line::from(vec![
        Span::styled(
            format!("{:<4} ", a.code()),
            if faded {
                theme::muted()
            } else {
                theme::fg(theme::palette().success)
            }
            .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("{icon} "), status_style),
        Span::styled(
            format!("[{}] ", a.artifact.kind.as_str()),
            if faded {
                theme::muted()
            } else {
                theme::secondary()
            },
        ),
        Span::styled(
            a.artifact.title.clone(),
            if faded { theme::muted() } else { theme::text() },
        ),
    ])
}

fn artifact_detail_lines(
    app: &TuiApp,
    snap: &TuiSnapshot,
    wire: &super::state::TuiArtifactWire,
    width: usize,
) -> Vec<Line<'static>> {
    let a = &wire.artifact;
    let now_ms = app.now_ms();
    let mut lines = vec![Line::from(vec![
        Span::styled(
            format!("{} ", wire.code()),
            Style::default()
                .fg(Color::Green)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(a.title.clone(), theme::text().add_modifier(Modifier::BOLD)),
    ])];
    let mut meta = vec![
        Span::styled(
            a.kind.as_str().to_uppercase(),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" · ", theme::muted()),
        Span::styled(
            a.status.as_str().to_uppercase(),
            artifact_status_color(a.status).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" · v{}", a.version), theme::muted()),
    ];
    if let Some(ref handle) = wire.created_by_handle {
        meta.push(Span::styled(format!(" · by @{handle}"), theme::muted()));
    } else if let Some(ref by) = a.created_by {
        meta.push(Span::styled(
            format!(" · by {}", snap.resolve_handle(&by.0)),
            theme::muted(),
        ));
    }
    meta.push(Span::styled(
        format!(" · {} ago", format_relative_time(now_ms, a.updated_at_ms)),
        theme::muted(),
    ));
    lines.push(Line::from(meta));

    if let (Some(ek), Some(eid)) = (a.entity_kind, a.entity_id.as_deref()) {
        let linked_label = match ek {
            estado_core::domain::EntityKind::Task => snap
                .tasks
                .iter()
                .find(|t| t.id.0 == eid)
                .map_or_else(|| eid.to_string(), |t| format!("#{} {}", t.code, t.title)),
            estado_core::domain::EntityKind::Epic => snap
                .epics
                .iter()
                .find(|e| e.id.0 == eid)
                .map_or_else(|| eid.to_string(), |e| format!("{} {}", e.code(), e.title)),
            estado_core::domain::EntityKind::Milestone => snap
                .milestones
                .iter()
                .find(|m| m.id.0 == eid)
                .map_or_else(|| eid.to_string(), |m| format!("{} {}", m.code(), m.title)),
            estado_core::domain::EntityKind::Decision => snap
                .decisions
                .iter()
                .find(|d| d.id.0 == eid)
                .map_or_else(|| eid.to_string(), |d| format!("{} {}", d.code(), d.title)),
            estado_core::domain::EntityKind::Question => snap
                .questions
                .iter()
                .find(|q| q.id.0 == eid)
                .map_or_else(|| eid.to_string(), |q| format!("{} {}", q.code(), q.title)),
            estado_core::domain::EntityKind::Artifact => eid.to_string(),
        };
        lines.push(kv_line("Linked", linked_label, Color::Cyan));
    }
    if let Some(ref rp) = a.repo_path {
        lines.push(kv_line("Path", rp.clone(), Color::LightBlue));
    }
    if let Some(ref url) = a.external_url {
        lines.push(kv_line("URL", url.clone(), Color::LightBlue));
    }
    if let Some(ref sha) = a.commit_sha {
        lines.push(kv_line("Commit", truncate(sha, 12), Color::Green));
    }
    if !a.summary.trim().is_empty() {
        lines.push(Line::from(""));
        lines.push(section_line("SUMMARY"));
        push_md(&mut lines, &a.summary, width, Style::default());
    }
    if !a.content_md.trim().is_empty() {
        lines.push(Line::from(""));
        lines.push(section_line("CONTENT"));
        push_md(&mut lines, &a.content_md, width, Style::default());
    }
    append_entity_discussion(
        &mut lines,
        app,
        snap,
        &format!("artifact:{}", a.id.0),
        width,
    );
    lines
}

// ---------------------------------------------------------------------------
// 6. Timeline
// ---------------------------------------------------------------------------

fn render_timeline(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    let wide = area.width >= 110;
    let (list_area, detail_area) = if wide {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(62), Constraint::Percentage(38)])
            .split(area);
        (cols[0], Some(share_wall(cols[1])))
    } else {
        (area, None)
    };
    let now_ms = app.now_ms();
    let focused = app.focus == FocusZone::MainList;
    let (items, detail) = {
        let Some(snap) = app.snapshot.as_ref() else {
            return;
        };
        let items: Vec<ListItem<'static>> = snap
            .events
            .iter()
            .map(|ev| ListItem::new(event_row(snap, ev, now_ms)))
            .collect();
        let detail = app
            .timeline_state
            .selected()
            .and_then(|i| snap.events.get(i))
            .map(|ev| event_detail_lines(snap, ev, now_ms));
        (items, detail)
    };
    let block = with_list_footer(
        theme::panel_with_meta(
            " Timeline ".into(),
            format!(" latest {} events ", items.len()),
            focused,
            list_area.width,
        ),
        &[],
        list_pos(app.timeline_state.selected(), items.len()),
        focused,
    );
    let inner = block.inner(list_area);
    frame.render_widget(block, list_area);
    app.register_click(list_area, ClickTarget::Pane(FocusZone::MainList));
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(Span::styled("  No activity yet.", theme::muted())),
            inner,
        );
    } else {
        let len = items.len();
        frame.render_stateful_widget(
            List::new(items)
                .highlight_style(theme::selection(focused))
                .highlight_symbol("▸ "),
            inner,
            &mut app.timeline_state,
        );
        let offset = app.timeline_state.offset();
        defer_scrollbar(app, list_area.right() - 1, inner, len, offset, focused);
        register_list_rows(
            app,
            inner,
            offset,
            len,
            |_| true,
            ClickTarget::SelectListRow,
        );
    }
    if let Some(da) = detail_area {
        let wall = capture_wall(frame, da, true);
        frame.render_widget(
            Paragraph::new(detail.unwrap_or_default())
                .wrap(Wrap { trim: false })
                .block(theme::panel(" Event ".to_string(), false)),
            da,
        );
        join_wall(frame, wall, focused);
    }
}

fn event_kind_color(kind: &str) -> Color {
    match kind.split('.').next().unwrap_or("") {
        "task" | "subtask" => Color::Cyan,
        "question" => Color::Yellow,
        "decision" => Color::Magenta,
        "message" | "thread" | "room" => Color::LightGreen,
        "agent" | "presence" | "telemetry" => Color::LightBlue,
        "project" => Color::LightRed,
        "epic" | "milestone" => Color::LightMagenta,
        _ => theme::palette().text,
    }
}

fn event_row(snap: &TuiSnapshot, ev: &EventEnvelope, now_ms: i64) -> Line<'static> {
    let actor = snap.resolve_handle(&ev.actor_principal_id.0);
    let is_agent = snap.is_agent_principal(&ev.actor_principal_id.0);
    Line::from(vec![
        Span::styled(
            format!("{:>4} ", format_relative_time(now_ms, ev.created_at_ms)),
            theme::muted(),
        ),
        Span::styled(
            format!("{:<20}", truncate(&ev.kind, 20)),
            Style::default().fg(event_kind_color(&ev.kind)),
        ),
        Span::styled(
            format!("{}{} ", if is_agent { "🤖 " } else { "" }, actor),
            theme::text().add_modifier(Modifier::BOLD),
        ),
        Span::raw(format_event_summary(ev)),
    ])
}

fn event_detail_lines(snap: &TuiSnapshot, ev: &EventEnvelope, now_ms: i64) -> Vec<Line<'static>> {
    let mut lines = vec![
        Line::from(Span::styled(
            ev.kind.clone(),
            Style::default()
                .fg(event_kind_color(&ev.kind))
                .add_modifier(Modifier::BOLD),
        )),
        kv_line("Seq", format!("#{}", ev.seq), theme::palette().text),
        kv_line(
            "When",
            format!("{} ago", format_relative_time(now_ms, ev.created_at_ms)),
            theme::palette().text,
        ),
        kv_line(
            "Actor",
            snap.resolve_handle(&ev.actor_principal_id.0),
            Color::Cyan,
        ),
    ];
    if let Some(ek) = &ev.entity_kind {
        lines.push(kv_line(
            "Entity",
            format!("{ek} {}", ev.entity_id.as_deref().unwrap_or("-")),
            Color::Magenta,
        ));
    }
    lines.push(Line::from(""));
    lines.push(section_line("PAYLOAD"));
    let pretty =
        serde_json::to_string_pretty(&ev.payload).unwrap_or_else(|_| ev.payload.to_string());
    push_text(&mut lines, &pretty, theme::secondary());
    lines
}

// ---------------------------------------------------------------------------
// 7. Party
// ---------------------------------------------------------------------------

fn effective_presence(a: &AgentRosterWire, now_ms: i64) -> PresenceState {
    if !a.agent.active {
        return PresenceState::Offline;
    }
    a.telemetry.clone().map_or(PresenceState::Offline, |t| {
        t.effective(now_ms).presence_state
    })
}

fn render_party(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    let now_ms = app.now_ms();
    let (callouts, items, detail) = {
        let Some(snap) = app.snapshot.as_ref() else {
            return;
        };
        let callouts: Vec<Line<'static>> = snap
            .agents
            .iter()
            .filter(|a| effective_presence(a, now_ms) == PresenceState::AwaitingApproval)
            .map(|a| {
                let tel = a.telemetry.as_ref();
                let summary = tel
                    .and_then(|t| t.approval_summary.as_deref())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("waiting for a permission prompt");
                let since = tel
                    .and_then(|t| t.approval_since_ms)
                    .map(|ts| format!(" · {} ago", format_relative_time(now_ms, ts)))
                    .unwrap_or_default();
                Line::from(vec![
                    Span::styled(" ⚠ ", theme::badge(Color::Yellow)),
                    Span::styled(
                        format!(" @{} ", a.agent.handle),
                        Style::default()
                            .fg(Color::Yellow)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(collapse_whitespace(summary)),
                    Span::styled(since, theme::muted()),
                ])
            })
            .collect();
        // One shared scale so rows compare: a taller sparkline means more events (#167).
        let activity: Vec<Vec<f64>> = snap
            .agents
            .iter()
            .map(|a| activity_series(snap, &a.agent.principal_id.0, now_ms, SPARK_CELLS * 2))
            .collect();
        let peak = activity.iter().flatten().copied().fold(0.0, f64::max);
        let items: Vec<ListItem<'static>> = snap
            .agents
            .iter()
            .zip(&activity)
            .map(|(a, series)| ListItem::new(agent_row(snap, a, now_ms, series, peak)))
            .collect();
        let detail = app
            .party_state
            .selected()
            .and_then(|i| snap.agents.get(i))
            .map(|a| agent_detail_lines(snap, a, now_ms));
        (callouts, items, detail)
    };

    let mut rest = area;
    if !callouts.is_empty() {
        let h = (callouts.len() as u16 + 2).min(area.height / 2);
        let parts = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(h), Constraint::Min(3)])
            .split(area);
        frame.render_widget(
            Paragraph::new(callouts).block(theme::callout(
                " Awaiting approval — check the agent's terminal ".to_string(),
                theme::palette().warning,
            )),
            parts[0],
        );
        rest = parts[1];
    }

    let wide = rest.width >= 120;
    let (list_area, detail_area) = if wide {
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(62), Constraint::Percentage(38)])
            .split(rest);
        (cols[0], Some(share_wall(cols[1])))
    } else {
        (rest, None)
    };

    let focused = app.focus == FocusZone::MainList;
    let block = with_list_footer(
        theme::panel_with_meta(
            " Party ".into(),
            format!(" {} agents ", items.len()),
            focused,
            list_area.width,
        ),
        &[],
        list_pos(app.party_state.selected(), items.len()),
        focused,
    );
    let inner = block.inner(list_area);
    frame.render_widget(block, list_area);
    app.register_click(list_area, ClickTarget::Pane(FocusZone::MainList));
    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled("  No agents have joined yet.", theme::muted())),
                Line::from(Span::styled(
                    "  Run `estado join --tool <claude|codex|agy> --role worker` in an agent session.",
                    theme::muted(),
                )),
            ]),
            inner,
        );
    } else {
        let len = items.len();
        frame.render_stateful_widget(
            List::new(items)
                .highlight_style(theme::selection(focused))
                .highlight_symbol("▸ "),
            inner,
            &mut app.party_state,
        );
        let offset = app.party_state.offset();
        defer_scrollbar(app, list_area.right() - 1, inner, len, offset, focused);
        register_list_rows(
            app,
            inner,
            offset,
            len,
            |_| true,
            ClickTarget::SelectListRow,
        );
    }
    if let Some(da) = detail_area {
        let wall = capture_wall(frame, da, true);
        frame.render_widget(
            Paragraph::new(detail.unwrap_or_default())
                .wrap(Wrap { trim: false })
                .block(theme::panel(" Agent ".to_string(), false)),
            da,
        );
        join_wall(frame, wall, focused);
    }
}

fn presence_indicator(state: PresenceState) -> (&'static str, Color) {
    match state {
        PresenceState::Active => ("●", Color::Green),
        PresenceState::Listening => ("●", Color::LightBlue),
        PresenceState::AwaitingApproval => ("◉", Color::Yellow),
        PresenceState::PullOnly => ("○", Color::Blue),
        PresenceState::Offline => ("○", theme::palette().text),
    }
}

fn quota_spans(label: &str, pct: Option<u8>) -> Vec<Span<'static>> {
    let mut spans = vec![Span::styled(format!("{label} "), theme::muted())];
    match pct {
        Some(p) => {
            let color = if p <= 10 {
                Color::Red
            } else if p <= 30 {
                Color::Yellow
            } else {
                Color::Green
            };
            // Remaining quota: the bar runs critical → calm, so a full bar ends calm (#167).
            let [calm, warn, critical] = theme::palette().heat_ramp;
            spans.extend(progress_spans(p, 6, &[critical, warn, calm]));
            spans.push(Span::styled(format!("{p:>3}%"), Style::default().fg(color)));
        }
        None => spans.push(Span::styled("  n/a    ", theme::muted())),
    }
    spans
}

/// Cells in a Party row's activity sparkline (two time buckets per braille cell).
const SPARK_CELLS: usize = 8;

/// Per-agent activity over time (#167). The snapshot carries no quota history (telemetry is one
/// latest sample per agent), so this counts the agent's own events among the snapshot's recent
/// project events, in `buckets` equal slices from the oldest of those events to now.
fn activity_series(
    snap: &TuiSnapshot,
    principal_id: &str,
    now_ms: i64,
    buckets: usize,
) -> Vec<f64> {
    let mut series = vec![0.0; buckets];
    let Some(start) = snap.events.iter().map(|e| e.created_at_ms).min() else {
        return series;
    };
    if buckets == 0 {
        return series;
    }
    let span = i128::from(now_ms.saturating_sub(start).max(1));
    for ev in snap
        .events
        .iter()
        .filter(|e| e.actor_principal_id.0 == principal_id)
    {
        let offset = i128::from(ev.created_at_ms.saturating_sub(start)).clamp(0, span);
        let idx = usize::try_from(offset * buckets as i128 / (span + 1)).unwrap_or(0);
        series[idx.min(buckets - 1)] += 1.0;
    }
    series
}

/// Braille sparkline rows for `series` scaled to `peak`: active cells in the accent colour,
/// empty ones blank.
fn sparkline_rows(series: &[f64], peak: f64, cells: usize, rows: usize) -> Vec<Vec<Span<'static>>> {
    charts::braille_chart(series, &[], peak, cells, rows)
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|cell| {
                    let style = if cell.primary {
                        theme::accent()
                    } else {
                        theme::muted()
                    };
                    Span::styled(cell.ch.to_string(), style)
                })
                .collect()
        })
        .collect()
}

fn agent_row(
    snap: &TuiSnapshot,
    a: &AgentRosterWire,
    now_ms: i64,
    activity: &[f64],
    peak: f64,
) -> Line<'static> {
    let presence = effective_presence(a, now_ms);
    let (dot, dot_color) = presence_indicator(presence);
    let offline = presence == PresenceState::Offline;
    let mut spans = vec![
        Span::styled(format!("{dot} "), Style::default().fg(dot_color)),
        Span::styled(
            format!("@{:<20}", truncate(&a.agent.handle, 20)),
            if offline {
                theme::muted()
            } else {
                theme::text().add_modifier(Modifier::BOLD)
            },
        ),
    ];
    if a.agent.is_coordinator {
        spans.push(Span::styled("★ ", Style::default().fg(Color::Yellow)));
    } else {
        spans.push(Span::raw("  "));
    }
    spans.push(Span::styled(
        // 12 wide: "coordinator" (11) still gets a space before the presence column.
        format!("{:<12}", a.agent.role_profile.as_str()),
        Style::default().fg(Color::Magenta),
    ));
    spans.push(Span::styled(
        format!("{:<18}", presence.as_str()),
        Style::default().fg(dot_color),
    ));
    spans.push(Span::styled(
        format!("L{} ", a.active_lease_count),
        theme::muted(),
    ));
    if let Some(row) = sparkline_rows(activity, peak, SPARK_CELLS, 1).pop() {
        spans.extend(row);
        spans.push(Span::raw(" "));
    }
    let tel = a.telemetry.as_ref();
    spans.extend(quota_spans("5h", tel.and_then(|t| t.short_term_pct)));
    spans.push(Span::raw(" "));
    spans.extend(quota_spans("7d", tel.and_then(|t| t.long_term_pct)));
    if let Some(tid) = tel.and_then(|t| t.current_task_id.as_ref())
        && let Some(code) = task_code(snap, tid)
    {
        spans.push(Span::styled(
            format!("  #{code}"),
            Style::default().fg(Color::Cyan),
        ));
    }
    Line::from(spans)
}

fn agent_detail_lines(snap: &TuiSnapshot, a: &AgentRosterWire, now_ms: i64) -> Vec<Line<'static>> {
    let presence = effective_presence(a, now_ms);
    let (dot, color) = presence_indicator(presence);
    let ag = &a.agent;
    let mut lines = vec![
        Line::from(vec![
            Span::styled(format!("{dot} "), Style::default().fg(color)),
            Span::styled(
                format!("@{}", ag.handle),
                theme::text().add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if ag.is_coordinator {
                    "  ★ coordinator"
                } else {
                    ""
                },
                Style::default().fg(Color::Yellow),
            ),
        ]),
        Line::from(Span::styled(
            format!(
                "{} · {}",
                presence.as_str(),
                a.telemetry
                    .as_ref()
                    .map(|t| format!(
                        "seen {} ago",
                        format_relative_time(now_ms, t.last_heartbeat_at_ms.max(t.updated_at_ms))
                    ))
                    .unwrap_or_else(|| "no telemetry".into())
            ),
            Style::default().fg(color),
        )),
        Line::from(""),
        kv_line("Role", ag.role_profile.as_str().to_string(), Color::Magenta),
        kv_line(
            "Tool",
            ag.tool.clone().unwrap_or_else(|| "-".into()),
            theme::palette().text,
        ),
        kv_line(
            "Pool / delivery",
            format!("{} · {}", ag.pool_mode.as_str(), ag.delivery_mode.as_str()),
            theme::palette().text,
        ),
        kv_line(
            "Leases",
            format!("{} / {} max", a.active_lease_count, ag.max_concurrent_tasks),
            theme::palette().text,
        ),
        kv_line(
            "Joined",
            format!("{} ago", format_relative_time(now_ms, ag.joined_at_ms)),
            theme::palette().text,
        ),
    ];
    if let Some(wt) = &ag.worktree_path {
        lines.push(kv_line("Worktree", wt.clone(), theme::palette().text));
    }
    if !ag.capabilities.is_empty() {
        lines.push(kv_line(
            "Capabilities",
            ag.capabilities.join(", "),
            theme::palette().text,
        ));
    }
    if let Some(t) = &a.telemetry {
        lines.push(Line::from(""));
        lines.push(section_line("QUOTA"));
        lines.push(quota_detail_line(
            "Short-term",
            t.short_term_pct,
            t.short_term_resets_at_ms,
            now_ms,
        ));
        lines.push(quota_detail_line(
            "Long-term",
            t.long_term_pct,
            t.long_term_resets_at_ms,
            now_ms,
        ));
        let (qs, qc) = match t.quota_state {
            QuotaState::Ok => ("ok", Color::Green),
            QuotaState::Low => ("low", Color::Yellow),
            QuotaState::Exhausted => ("exhausted", Color::Red),
            QuotaState::Unknown => ("unknown", theme::palette().text),
        };
        lines.push(kv_line("State", qs.to_string(), qc));
        if let Some(tid) = &t.current_task_id
            && let Some(task) = snap.tasks.iter().find(|x| &x.id == tid)
        {
            lines.push(Line::from(""));
            lines.push(section_line("WORKING ON"));
            lines.push(Line::from(vec![
                Span::styled(
                    format!("#{} ", task.code),
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::raw(task.title.clone()),
                Span::styled(format!(" · {}%", task.effective_pct()), theme::muted()),
            ]));
        }
        append_approval(&mut lines, t, now_ms);
    }
    append_activity(&mut lines, snap, a, now_ms);
    lines
}

/// `ACTIVITY` chart in the agent inspector (#167): the agent's events over the snapshot's
/// recent-events window (the only per-agent time series the snapshot has).
fn append_activity(
    lines: &mut Vec<Line<'static>>,
    snap: &TuiSnapshot,
    a: &AgentRosterWire,
    now_ms: i64,
) {
    const CELLS: usize = 24;
    let series = activity_series(snap, &a.agent.principal_id.0, now_ms, CELLS * 2);
    let mine: f64 = series.iter().sum();
    let peak = series.iter().copied().fold(0.0, f64::max);
    lines.push(Line::from(""));
    lines.push(section_line("ACTIVITY"));
    lines.extend(
        sparkline_rows(&series, peak, CELLS, 2)
            .into_iter()
            .map(Line::from),
    );
    let window = snap
        .events
        .iter()
        .map(|e| e.created_at_ms)
        .min()
        .map(|start| format!(" over {}", format_duration_ms(now_ms.saturating_sub(start))))
        .unwrap_or_default();
    lines.push(Line::from(Span::styled(
        format!(
            "{mine} of the last {} project events{window}",
            snap.events.len()
        ),
        theme::muted(),
    )));
}

fn append_approval(lines: &mut Vec<Line<'static>>, t: &AgentTelemetry, now_ms: i64) {
    if t.presence_state != PresenceState::AwaitingApproval {
        return;
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "⚠ AWAITING APPROVAL",
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )));
    if let Some(s) = &t.approval_summary {
        push_text(lines, s, Style::default().fg(Color::Yellow));
    }
    if let Some(ts) = t.approval_since_ms {
        lines.push(Line::from(Span::styled(
            format!("since {} ago", format_relative_time(now_ms, ts)),
            theme::muted(),
        )));
    }
}

fn quota_detail_line(
    label: &str,
    pct: Option<u8>,
    resets: Option<i64>,
    now_ms: i64,
) -> Line<'static> {
    let mut spans = vec![Span::styled(
        format!("{label:<11}"),
        theme::secondary().add_modifier(Modifier::BOLD),
    )];
    spans.extend(quota_spans("", pct).into_iter().skip(1));
    if let Some(r) = resets
        && r > now_ms
    {
        spans.push(Span::styled(
            format!(" resets in {}", format_duration_ms(r - now_ms)),
            theme::muted(),
        ));
    }
    Line::from(spans)
}

// ---------------------------------------------------------------------------
// Messages (Rooms, entity chats)
// ---------------------------------------------------------------------------

/// Render chat messages as pre-wrapped lines (exact line count for bottom anchoring).
/// Participants get distinct colors by first appearance; agents get a 🤖 icon.
fn message_lines(
    snap: Option<&TuiSnapshot>,
    messages: &[Message],
    now_ms: i64,
    width: usize,
) -> Vec<Line<'static>> {
    chat_lines(snap, messages, now_ms, width).0
}

/// A one-line muted note in place of a chat ("Loading…", "No messages yet"), no messages.
fn note_lines(text: &str) -> (Vec<Line<'static>>, Vec<usize>) {
    (
        vec![Line::from(Span::styled(text.to_string(), theme::muted()))],
        Vec::new(),
    )
}

/// [`message_lines`] plus the line each message's header starts on (#161: `Y` copies the
/// message at the bottom of the chat).
fn chat_lines(
    snap: Option<&TuiSnapshot>,
    messages: &[Message],
    now_ms: i64,
    width: usize,
) -> (Vec<Line<'static>>, Vec<usize>) {
    let mut colors: HashMap<String, Color> = HashMap::new();
    let mut lines = Vec::new();
    let mut starts = Vec::with_capacity(messages.len());
    let body_w = width.saturating_sub(2).max(8);
    for (i, m) in messages.iter().enumerate() {
        let pid = m
            .author_principal_id
            .as_ref()
            .map_or_else(|| "system".to_string(), |p| p.0.clone());
        let next = colors.len();
        let color = *colors
            .entry(pid.clone())
            .or_insert(PARTICIPANT_COLORS[next % PARTICIPANT_COLORS.len()]);
        let handle = match (snap, &m.author_principal_id) {
            (Some(s), Some(p)) => s.resolve_handle(&p.0),
            (None, Some(p)) => super::state::short_principal_id(&p.0),
            (_, None) => "system".to_string(),
        };
        let is_agent = snap.is_some_and(|s| s.is_agent_principal(&pid));
        if i > 0 {
            lines.push(Line::from(""));
        }
        starts.push(lines.len());
        let mut header = Vec::new();
        if is_agent {
            header.push(Span::raw("🤖 "));
        }
        header.push(Span::styled(
            handle,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
        header.push(Span::styled(
            format!(" · {}", format_relative_time(now_ms, m.created_at_ms)),
            theme::muted(),
        ));
        if m.edited_at_ms.is_some() {
            header.push(Span::styled(" · edited", theme::muted()));
        }
        lines.push(Line::from(header));
        if m.deleted_at_ms.is_some() {
            lines.push(Line::from(Span::styled(
                "  (message deleted)",
                theme::muted().add_modifier(Modifier::ITALIC),
            )));
            continue;
        }
        // Lightweight Markdown, pre-wrapped so the line count stays exact (#161).
        for row in super::markdown::lines(&m.body, body_w, Style::default(), true) {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(row.spans);
            lines.push(Line::from(spans));
        }
    }
    (lines, starts)
}

/// Estimated rendered rows of `lines` word-wrapped at `width`, plus one row of slack so the
/// end of the content is always reachable.
fn wrapped_rows(lines: &[Line<'_>], width: u16) -> usize {
    let w = usize::from(width.max(1));
    let rows: usize = lines
        .iter()
        .map(|l| {
            let text: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
            wrap_text(&text, w).len().max(1)
        })
        .sum();
    rows + 1
}

/// Clamp the top-anchored inspector scroll to the content in `area` (#148: `G`, wheel and
/// repeated `j` must never scroll the text away into blank space).
fn clamp_top_scroll(app: &mut TuiApp, lines: &[Line<'_>], area: Rect) -> u16 {
    let max = wrapped_rows(lines, area.width).saturating_sub(usize::from(area.height));
    let max = u16::try_from(max).unwrap_or(u16::MAX);
    app.inspector_scroll = app.inspector_scroll.min(max);
    app.inspector_scroll
}

/// Clamp a bottom-anchored chat pane (`inspector_scroll` = lines up from the newest message)
/// and return the paragraph's top offset.
fn clamp_bottom_scroll(app: &mut TuiApp, total_lines: usize, height: u16) -> u16 {
    let max_up = total_lines.saturating_sub(usize::from(height));
    app.inspector_scroll = app
        .inspector_scroll
        .min(u16::try_from(max_up).unwrap_or(u16::MAX));
    bottom_anchored_scroll(total_lines, height, app.inspector_scroll)
}

fn bottom_anchored_scroll(total_lines: usize, height: u16, up: u16) -> u16 {
    let max_top = total_lines.saturating_sub(height as usize);
    u16::try_from(max_top.saturating_sub(up as usize)).unwrap_or(u16::MAX)
}

fn str_width(s: &str) -> usize {
    Span::raw(s).width()
}

/// Word-wrap `text` to `width` display columns (hard-splitting over-long words).
fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(4);
    let mut out = Vec::new();
    for raw in text.split('\n') {
        let raw = raw.trim_end_matches('\r');
        if raw.trim().is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0usize;
        for word in raw.split(' ') {
            let w = str_width(word);
            if w > width {
                if cur_w > 0 {
                    out.push(std::mem::take(&mut cur));
                    cur_w = 0;
                }
                let mut tmp = [0u8; 4];
                for ch in word.chars() {
                    let cw = str_width(ch.encode_utf8(&mut tmp));
                    if cur_w + cw > width {
                        out.push(std::mem::take(&mut cur));
                        cur_w = 0;
                    }
                    cur.push(ch);
                    cur_w += cw;
                }
                continue;
            }
            let sep = usize::from(cur_w > 0);
            if cur_w > 0 && cur_w + sep + w > width {
                out.push(std::mem::take(&mut cur));
                cur_w = 0;
            }
            if !cur.is_empty() {
                cur.push(' ');
                cur_w += 1;
            }
            cur.push_str(word);
            cur_w += w;
        }
        out.push(cur);
    }
    out
}

// ---------------------------------------------------------------------------
// Shared styling & formatting helpers
// ---------------------------------------------------------------------------

fn action_key_style(bg: Color) -> Style {
    theme::badge(bg)
}

fn section_style(active: bool) -> Style {
    theme::title(active).add_modifier(Modifier::BOLD)
}

fn section_line(title: &str) -> Line<'static> {
    Line::from(Span::styled(title.to_string(), theme::heading()))
}

fn kv_line(label: &str, value: String, style: impl Into<Style>) -> Line<'static> {
    Line::from(vec![
        Span::styled(format!("{label}: "), theme::label()),
        Span::styled(value, style.into()),
    ])
}

/// Append a person- or agent-written body as lightweight Markdown, wrapped to `width` (#161).
fn push_md(lines: &mut Vec<Line<'static>>, text: &str, width: usize, style: Style) {
    lines.extend(super::markdown::lines(text, width, style, true));
}

fn push_text(lines: &mut Vec<Line<'static>>, text: &str, style: Style) {
    for raw in text.trim_end().lines() {
        lines.push(Line::from(Span::styled(raw.to_string(), style)));
    }
}

/// Smooth eighth-block meter (`#157`) coloured as a gradient (#167): each filled cell takes the
/// `ramp` colour at its position across the whole bar, so fuller bars reach further along it.
/// The numeric % is drawn by the caller.
fn progress_spans(pct: u8, width: usize, ramp: &[Color; 3]) -> Vec<Span<'static>> {
    let (filled, track) = charts::meter(pct, width);
    let last = width.saturating_sub(1).max(1) as f64;
    let mut spans: Vec<Span<'static>> = filled
        .chars()
        .enumerate()
        .map(|(i, ch)| {
            Span::styled(
                ch.to_string(),
                theme::fg(theme::ramp(ramp, i as f64 / last)),
            )
        })
        .collect();
    spans.push(Span::styled(track, theme::bar_track()));
    spans
}

fn task_status_badge(status: TaskStatus) -> (&'static str, Style) {
    theme::task_status(status)
}

fn priority_color(priority: u8) -> Style {
    theme::priority(priority)
}

fn sure_color(sure: u8) -> Style {
    theme::sure(sure)
}

fn decision_status_color(status: DecisionStatus) -> Style {
    theme::decision_status(status)
}

fn task_code(snap: &TuiSnapshot, id: &TaskId) -> Option<String> {
    snap.tasks
        .iter()
        .find(|t| &t.id == id)
        .map(|t| t.code.clone())
}

fn short_handle(handle: &str) -> &str {
    handle.rsplit('/').next().unwrap_or(handle)
}

/// Truncate to `max` characters, appending `…` when shortened.
fn truncate(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    let count = s.chars().count();
    if count <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn pad_right(s: &str, width: usize) -> String {
    let w = str_width(s);
    if w >= width {
        s.to_string()
    } else {
        format!("{s}{}", " ".repeat(width - w))
    }
}

// ---------------------------------------------------------------------------
// Test support (shared with overlays.rs tests)
// ---------------------------------------------------------------------------

#[cfg(test)]
pub(crate) mod test_support {
    use super::super::state::{
        AgentRosterWire, CalmInboxWire, InboxCountsWire, TuiApp, TuiOverviewMetrics,
        TuiProjectSummary, TuiServerInfo, TuiSnapshot,
    };
    use estado_core::domain::{
        CapsuleEntityKind, CodeMode, ContextCapsule, Decision, DecisionStatus, EntityKind, Epic,
        EpicStatus, EventEnvelope, InboundTrustPolicy, Message, Milestone, MilestoneStatus,
        Project, Question, QuestionState, Room, SubscriptionState, Task, TaskSize, TaskStatus,
        TestStatus, Thread, ThreadScopeKind, ThreadStatus, ThreadSubscription,
    };
    use estado_core::identity::{
        AgentRoleProfile, AgentTelemetry, DeliveryMode, InboxItem, InboxTier, PoolMode,
        PresenceState, ProjectAgent, QuotaState,
    };
    use estado_core::ids::{
        CapsuleId, DecisionId, EpicId, EventId, MessageId, MilestoneId, PrincipalId, ProjectId,
        QuestionId, RoomId, TaskId, ThreadId,
    };
    use estado_core::metrics::{
        BurnupSeries, CriticalPath, EpicRollup, EtaBand, MilestoneRollup, NextDeliverable,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use std::collections::HashMap;

    pub const NOW: i64 = 1_800_000_000_000;
    pub const HUMAN: &str = "prn_human";
    pub const AGENT_A: &str = "prn_claude";
    pub const AGENT_B: &str = "prn_agy";

    fn pid() -> ProjectId {
        ProjectId("prj_estado".into())
    }

    pub fn project(paused: bool) -> Project {
        Project {
            id: pid(),
            slug: "estado".into(),
            name: "Estado".into(),
            description: "Collaborative project state".into(),
            root_path: None,
            git_remote: None,
            code_mode: CodeMode::LocalGit,
            paused,
            paused_reason: paused.then(|| "Emergency brake drill".into()),
            paused_at_ms: paused.then_some(NOW - 60_000),
            patrol_interval_secs: 60,
            inbound_trust_policy: InboundTrustPolicy::ProjectMembersOnly,
            max_gate_retries: 2,
            version: 1,
            created_at_ms: NOW - 86_400_000,
            updated_at_ms: NOW - 60_000,
        }
    }

    pub fn task(num: u32, sub: Option<u32>, status: TaskStatus, priority: u8, title: &str) -> Task {
        let code = sub.map_or_else(|| num.to_string(), |s| format!("{num}.{s}"));
        Task {
            id: TaskId(format!("tsk_{code}")),
            project_id: pid(),
            epic_id: Some(EpicId("epc_8".into())),
            milestone_id: Some(MilestoneId("ms_4".into())),
            parent_task_id: sub.map(|_| TaskId(format!("tsk_{num}"))),
            task_num: num,
            sub_num: sub,
            code,
            title: title.into(),
            description: format!("Full description of {title}"),
            status,
            priority,
            size: TaskSize::M,
            area_tags: vec!["tui".into()],
            pct: if status == TaskStatus::InProgress {
                45
            } else {
                0
            },
            status_msg: (status == TaskStatus::InProgress).then(|| "rendering views".into()),
            stall_reason: (status == TaskStatus::Stalled).then(|| "Waiting on Q71".into()),
            stall_question_id: None,
            assignee_principal_id: (status == TaskStatus::InProgress)
                .then(|| PrincipalId(AGENT_A.into())),
            created_by_principal_id: None,
            active_ms_accum: 3_600_000,
            blocked_ms_accum: 0,
            pace_drift_level: 0,
            branch: Some("main".into()),
            commit_sha: None,
            pr_url: None,
            no_commit: false,
            review_cycle: 0,
            harness_retry_count: 0,
            completed_at_ms: None,
            deleted_at_ms: None,
            version: 1,
            created_at_ms: NOW - 7_200_000,
            updated_at_ms: NOW - 120_000,
        }
    }

    fn agent(
        principal: &str,
        handle: &str,
        presence: PresenceState,
        coordinator: bool,
    ) -> AgentRosterWire {
        AgentRosterWire {
            agent: ProjectAgent {
                project_id: pid(),
                principal_id: PrincipalId(principal.into()),
                handle: handle.into(),
                display_name: handle.into(),
                owner_principal_id: Some(PrincipalId(HUMAN.into())),
                tool: Some("claude".into()),
                role_profile: if coordinator {
                    AgentRoleProfile::Coordinator
                } else {
                    AgentRoleProfile::Worker
                },
                is_coordinator: coordinator,
                pool_mode: PoolMode::OwnerPool,
                max_concurrent_tasks: 2,
                min_quota_pct: None,
                capabilities: vec!["claude".into()],
                delivery_mode: DeliveryMode::Push,
                session_id: None,
                worktree_path: Some("/repo/estado".into()),
                active: true,
                joined_at_ms: NOW - 3_600_000,
                left_at_ms: None,
            },
            telemetry: Some(AgentTelemetry {
                principal_id: PrincipalId(principal.into()),
                project_id: pid(),
                presence_state: presence,
                delivery_mode: DeliveryMode::Push,
                short_term_pct: Some(80),
                short_term_resets_at_ms: Some(NOW + 3_600_000),
                long_term_pct: Some(25),
                long_term_resets_at_ms: None,
                quota_state: QuotaState::Ok,
                current_task_id: (presence == PresenceState::Listening)
                    .then(|| TaskId("tsk_138".into())),
                approval_summary: (presence == PresenceState::AwaitingApproval)
                    .then(|| "Run cargo install --path crates/estado-cli".into()),
                approval_since_ms: (presence == PresenceState::AwaitingApproval)
                    .then_some(NOW - 90_000),
                approval_source: None,
                last_heartbeat_at_ms: NOW - 5_000,
                updated_at_ms: NOW - 5_000,
            }),
            active_lease_count: 1,
        }
    }

    /// Mirrors the server (D47): `blocking` is derived from `priority == 0`.
    pub fn question(num: u32, state: QuestionState, priority: u8, title: &str) -> Question {
        Question {
            id: QuestionId(format!("qst_{num}")),
            project_id: pid(),
            num,
            task_id: Some(TaskId("tsk_143".into())),
            epic_id: None,
            title: title.into(),
            why: "Reconnects create ghost agents".into(),
            body: "Server-side reclaim by session id".into(),
            options: vec!["Yes now".into(), "Later".into()],
            state,
            priority,
            blocking: priority == 0,
            current_pick: Some("Yes: reclaim by session id".into()),
            current_pick_sure: Some(80),
            current_pick_by: Some(PrincipalId(AGENT_A.into())),
            answer_summary: (state == QuestionState::Answered).then(|| "Ship it".into()),
            answered_by: (state == QuestionState::Answered).then(|| PrincipalId(HUMAN.into())),
            retire_reason: None,
            asked_by: Some(PrincipalId(AGENT_A.into())),
            version: 1,
            created_at_ms: NOW - 600_000,
            updated_at_ms: NOW - 600_000,
            resolved_at_ms: None,
        }
    }

    fn inbox_item(
        id: &str,
        tier: InboxTier,
        kind: &str,
        thread: Option<&str>,
        payload: serde_json::Value,
    ) -> InboxItem {
        InboxItem {
            id: id.into(),
            project_id: pid(),
            recipient_principal_id: PrincipalId(HUMAN.into()),
            tier,
            kind: kind.into(),
            entity_kind: None,
            entity_id: None,
            thread_id: thread.map(|t| ThreadId(t.into())),
            message_id: None,
            payload,
            dedupe_key: None,
            created_at_ms: NOW - 30_000,
            delivered_at_ms: None,
            read_at_ms: None,
            acked_at_ms: None,
        }
    }

    pub fn message(seq: i64, author: &str, body: &str) -> Message {
        Message {
            id: MessageId(format!("msg_{seq}")),
            project_id: pid(),
            thread_id: ThreadId("thr_planning".into()),
            seq_in_thread: seq,
            author_principal_id: Some(PrincipalId(author.into())),
            on_behalf_of_principal_id: None,
            body: body.into(),
            mentions: vec![],
            reply_to_message_id: None,
            promoted_to_kind: None,
            promoted_to_id: None,
            edited_at_ms: None,
            deleted_at_ms: None,
            created_at_ms: NOW - 60_000 + seq * 1_000,
        }
    }

    fn thread(
        id: &str,
        room: Option<&str>,
        title: &str,
        entity: Option<(EntityKind, &str)>,
    ) -> Thread {
        Thread {
            id: ThreadId(id.into()),
            project_id: pid(),
            scope_kind: if room.is_some() {
                ThreadScopeKind::Room
            } else {
                ThreadScopeKind::Entity
            },
            room_id: room.map(|r| RoomId(r.into())),
            entity_kind: entity.map(|(k, _)| k),
            entity_id: entity.map(|(_, e)| e.to_string()),
            title: title.into(),
            root_message_id: None,
            promoted_entity_kind: None,
            promoted_entity_id: None,
            status: ThreadStatus::Open,
            next_msg_seq: 3,
            created_by: None,
            created_at_ms: NOW - 3_600_000,
            updated_at_ms: NOW - 60_000,
            last_message_at_ms: Some(NOW - 60_000),
        }
    }

    pub fn capsule() -> ContextCapsule {
        ContextCapsule {
            id: CapsuleId("cap_138".into()),
            project_id: pid(),
            entity_kind: CapsuleEntityKind::Task,
            entity_id: "tsk_138".into(),
            goal: "Seven-view Mission Control".into(),
            acceptance_criteria: "All views render in TestBackend".into(),
            plan_md: "1. views\n2. overlays".into(),
            linked_decisions: vec!["D44".into()],
            linked_questions: vec![],
            branch: Some("main".into()),
            commit_sha: None,
            pr_url: None,
            files_touched: vec!["crates/estado-cli/src/tui/views.rs".into()],
            test_status: TestStatus::Passing,
            test_summary: Some("lib tests green".into()),
            remaining_steps: vec!["wire mouse".into()],
            pitfalls: vec!["one row per list item".into()],
            checkpoint_note: Some("Views compile; tests next".into()),
            checkpointed_by: Some(PrincipalId(AGENT_A.into())),
            checkpointed_at_ms: Some(NOW - 120_000),
            version: 1,
            created_at_ms: NOW - 600_000,
            updated_at_ms: NOW - 120_000,
        }
    }

    pub fn snapshot(paused: bool) -> TuiSnapshot {
        let ms = Milestone {
            id: MilestoneId("ms_4".into()),
            project_id: pid(),
            num: 4,
            slug: "tui".into(),
            title: "Full-Featured Interactive Terminal App".into(),
            description: String::new(),
            target_date: Some("2026-12-31".into()),
            status: MilestoneStatus::Open,
            sort_order: 4,
            version: 1,
            created_at_ms: NOW - 86_400_000,
            updated_at_ms: NOW - 86_400_000,
            closed_at_ms: None,
        };
        let epic = Epic {
            id: EpicId("epc_8".into()),
            project_id: pid(),
            num: 8,
            milestone_id: Some(MilestoneId("ms_4".into())),
            title: "Multi-Server, Multi-Project Connection & Live SSE".into(),
            outcome: "Launch from any folder".into(),
            description: String::new(),
            status: EpicStatus::InProgress,
            priority: 1,
            sort_order: 1,
            version: 1,
            created_at_ms: NOW - 86_400_000,
            updated_at_ms: NOW - 86_400_000,
            closed_at_ms: None,
        };
        let tasks = vec![
            task(
                138,
                None,
                TaskStatus::InProgress,
                1,
                "Build full 7-view Mission Control TUI",
            ),
            task(
                138,
                Some(1),
                TaskStatus::Defined,
                1,
                "Board split inspector",
            ),
            task(
                139,
                None,
                TaskStatus::Defined,
                2,
                "Quick jump and help overlay",
            ),
            task(140, None, TaskStatus::Stalled, 1, "Interactive TUI actions"),
            task(100, None, TaskStatus::Done, 2, "Bootstrap core"),
        ];
        let mut member_handles = HashMap::new();
        member_handles.insert(HUMAN.to_string(), "maya".to_string());
        TuiSnapshot {
            project: project(paused),
            milestones: vec![ms],
            epics: vec![epic],
            tasks,
            metrics: TuiOverviewMetrics {
                milestone_rollups: vec![MilestoneRollup {
                    milestone_id: MilestoneId("ms_4".into()),
                    code: "MS4".into(),
                    title: "Full-Featured Interactive Terminal App".into(),
                    pct: 30,
                    done_tasks: 1,
                    total_tasks: 5,
                    done_weight: 4,
                    total_weight: 20,
                    ready_to_close: false,
                }],
                epic_rollups: vec![EpicRollup {
                    epic_id: EpicId("epc_8".into()),
                    code: "E8".into(),
                    title: "Multi-Server".into(),
                    outcome: "Launch from any folder".into(),
                    pct: 45,
                    done_tasks: 0,
                    total_tasks: 2,
                    in_progress: 1,
                    in_review: 0,
                    stalled: 0,
                    open_questions: 1,
                    remaining_weight: 8,
                    ready_to_close: false,
                }],
                task_rollups: vec![],
                eta_summary: Some(EtaBand::Estimate {
                    p50_ms: 21 * 60_000,
                    p85_ms: 35 * 60_000,
                    active_workers: 2,
                }),
                burnup: Some(BurnupSeries {
                    points: vec![],
                    scope_added_weight: 112,
                    total_weight: 560,
                    done_weight: 540,
                }),
                critical_path: Some(CriticalPath {
                    chain: vec![TaskId("tsk_138".into()), TaskId("tsk_140".into())],
                    bottleneck_head: Some(TaskId("tsk_138".into())),
                }),
                next_deliverable: Some(NextDeliverable {
                    epic_id: EpicId("epc_8".into()),
                    code: "E8".into(),
                    title: "Multi-Server".into(),
                    outcome: "Launch from any folder".into(),
                    remaining_tasks: 2,
                    remaining_weight: 8,
                    pct: 45,
                }),
            },
            questions: vec![
                question(
                    71,
                    QuestionState::Open,
                    0,
                    "Implement deterministic handles now?",
                ),
                question(70, QuestionState::Answered, 2, "Build all of MS4?"),
            ],
            decisions: vec![
                Decision {
                    id: DecisionId("dec_44".into()),
                    project_id: pid(),
                    num: 44,
                    question_id: Some(QuestionId("qst_71".into())),
                    task_id: Some(TaskId("tsk_143".into())),
                    epic_id: None,
                    title: "Build deterministic reconnect handles".into(),
                    body: "Approved in planning thread".into(),
                    alternatives: vec!["Client-side slug file: ghosts still accumulate".into()],
                    status: DecisionStatus::Accepted,
                    superseded_by_decision_id: None,
                    decided_by: Some(PrincipalId(AGENT_A.into())),
                    version: 1,
                    created_at_ms: NOW - 300_000,
                    updated_at_ms: NOW - 300_000,
                },
                Decision {
                    id: DecisionId("dec_43".into()),
                    project_id: pid(),
                    num: 43,
                    question_id: None,
                    task_id: None,
                    epic_id: None,
                    title: "Old superseded choice".into(),
                    body: String::new(),
                    alternatives: vec![],
                    status: DecisionStatus::Superseded,
                    superseded_by_decision_id: Some(DecisionId("dec_44".into())),
                    decided_by: None,
                    version: 1,
                    created_at_ms: NOW - 900_000,
                    updated_at_ms: NOW - 900_000,
                },
            ],
            artifacts: vec![crate::tui::state::TuiArtifactWire {
                artifact: estado_core::domain::Artifact {
                    id: estado_core::ids::ArtifactId("art_1".into()),
                    project_id: pid(),
                    num: 1,
                    kind: estado_core::domain::ArtifactKind::Plan,
                    status: estado_core::domain::ArtifactStatus::InReview,
                    title: "Artifacts Rollout Plan".into(),
                    summary: "First-class A# artifacts across server, CLI, Web & TUI".into(),
                    content_md: "# Rollout Plan\n\n- Phase 1: Core & CLI\n- Phase 2: Web & TUI"
                        .into(),
                    mime_type: "text/markdown".into(),
                    repo_path: Some("docs/artifacts.md".into()),
                    external_url: None,
                    entity_kind: Some(estado_core::domain::EntityKind::Task),
                    entity_id: Some("tsk_138".into()),
                    commit_sha: Some("abc1234".into()),
                    version: 1,
                    supersedes_artifact_id: None,
                    created_by: Some(PrincipalId(AGENT_B.into())),
                    updated_by: Some(PrincipalId(AGENT_B.into())),
                    created_at_ms: NOW - 120_000,
                    updated_at_ms: NOW - 60_000,
                    deleted_at_ms: None,
                },
                code: "A1".into(),
                created_by_handle: Some("maya/agy-owl".into()),
                updated_by_handle: Some("maya/agy-owl".into()),
            }],
            agents: vec![
                agent(AGENT_A, "maya/claude-owl", PresenceState::Listening, false),
                agent(
                    AGENT_B,
                    "maya/agy-owl",
                    PresenceState::AwaitingApproval,
                    true,
                ),
            ],
            events: vec![
                EventEnvelope {
                    id: EventId("evt_2".into()),
                    project_id: pid(),
                    seq: 2,
                    kind: "task.progress".into(),
                    entity_kind: Some("task".into()),
                    entity_id: Some("tsk_138".into()),
                    actor_principal_id: PrincipalId(AGENT_A.into()),
                    owner_principal_id: None,
                    credential_id: None,
                    origin_connector_id: None,
                    payload: serde_json::json!({ "code": "138", "pct": 45, "msg": "views compile" }),
                    created_at_ms: NOW - 45_000,
                },
                EventEnvelope {
                    id: EventId("evt_1".into()),
                    project_id: pid(),
                    seq: 1,
                    kind: "decision.recorded".into(),
                    entity_kind: Some("decision".into()),
                    entity_id: Some("dec_44".into()),
                    actor_principal_id: PrincipalId(HUMAN.into()),
                    owner_principal_id: None,
                    credential_id: None,
                    origin_connector_id: None,
                    payload: serde_json::json!({ "num": 44, "title": "Deterministic handles" }),
                    created_at_ms: NOW - 300_000,
                },
            ],
            inbox: CalmInboxWire {
                blocking: vec![inbox_item(
                    "ibx_1",
                    InboxTier::Blocking,
                    "message.mention",
                    Some("thr_planning"),
                    serde_json::json!({
                        "thread_title": "planning",
                        "room_slug": "general",
                        "author_handle": "maya",
                        "body": "@claude-owl can you take #143?"
                    }),
                )],
                ready_fyi: vec![inbox_item(
                    "ibx_2",
                    InboxTier::ReadyFyi,
                    "thread.reply",
                    Some("thr_planning"),
                    serde_json::json!({
                        "thread_title": "planning",
                        "room_slug": "general",
                        "author_handle": "maya/agy-owl",
                        "body": "Scaffold is green"
                    }),
                )],
                background: vec![inbox_item(
                    "ibx_3",
                    InboxTier::Background,
                    "patrol_digest",
                    None,
                    serde_json::json!({ "findings": [] }),
                )],
                counts: InboxCountsWire {
                    blocking: 1,
                    ready_fyi: 1,
                    background: 1,
                    total: 3,
                },
            },
            rooms: vec![Room {
                id: RoomId("rm_general".into()),
                project_id: pid(),
                slug: "general".into(),
                name: "General".into(),
                description: String::new(),
                coordinator_watch: true,
                archived: false,
                created_at_ms: NOW - 86_400_000,
                updated_at_ms: NOW - 86_400_000,
            }],
            threads: vec![
                thread("thr_planning", Some("rm_general"), "planning", None),
                thread("thr_task138", None, "", Some((EntityKind::Task, "tsk_138"))),
            ],
            member_handles,
            me_principal_id: Some(HUMAN.into()),
            fetched_at_ms: NOW - 2_000,
        }
    }

    /// App wired with servers, projects and a full snapshot, clock pinned to [`NOW`].
    pub fn app() -> TuiApp {
        let mut app = TuiApp::new(false);
        app.now_ms_override = Some(NOW);
        app.servers = vec![
            TuiServerInfo {
                name: "local".into(),
                server_url: "http://127.0.0.1:7421".into(),
                owner_handle: "maya".into(),
                is_default: true,
                human_handle: None,
            },
            TuiServerInfo {
                name: "team".into(),
                server_url: "https://estado.team.example".into(),
                owner_handle: "maya".into(),
                is_default: false,
                human_handle: Some("maya".into()),
            },
        ];
        app.projects = vec![
            TuiProjectSummary {
                project: project(false),
                done_tasks: 1,
                total_tasks: 5,
                open_questions: 1,
            },
            TuiProjectSummary {
                project: Project {
                    id: ProjectId("prj_voxel".into()),
                    slug: "voxel".into(),
                    name: "Voxel".into(),
                    ..project(false)
                },
                done_tasks: 3,
                total_tasks: 9,
                open_questions: 0,
            },
        ];
        app.sse_status = super::SseStatus::Connected;
        app.apply_snapshot(snapshot(false));
        app.active_thread_id = Some("thr_planning".into());
        app.active_thread_messages = vec![
            message(1, HUMAN, "When agents reconnect we get a new name"),
            message(2, AGENT_A, "Found it: @maya/agy-owl please take #143"),
        ];
        app.active_thread_subs = vec![ThreadSubscription {
            thread_id: ThreadId("thr_planning".into()),
            principal_id: PrincipalId(AGENT_B.into()),
            state: SubscriptionState::Subscribed,
            reason: "member".into(),
            last_read_message_id: None,
            last_read_seq: 0,
            created_at_ms: NOW - 3_600_000,
            updated_at_ms: NOW - 3_600_000,
        }];
        app
    }

    /// Draw exactly like `tui::run_tui` does (clear regions → views → overlays → cursor).
    pub fn draw(app: &mut TuiApp, width: u16, height: u16) -> Buffer {
        draw_with_cursor(app, width, height).0
    }

    /// [`draw`], plus where the terminal cursor was placed (`None`: hidden, no input focused).
    pub fn draw_with_cursor(
        app: &mut TuiApp,
        width: u16,
        height: u16,
    ) -> (Buffer, Option<(u16, u16)>) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        terminal
            .draw(|f| super::super::draw_frame(f, app))
            .expect("draw");
        // The frame set this thread's preset from `app.theme`; don't leak it into later tests.
        super::super::theme::clear_test_preset();
        let cursor = app.text_cursor;
        if let Some((x, y)) = cursor {
            let pos = terminal.get_cursor_position().expect("cursor position");
            assert_eq!((pos.x, pos.y), (x, y), "the frame put the cursor there");
        }
        (terminal.backend().buffer().clone(), cursor)
    }

    pub fn screen(buf: &Buffer) -> String {
        let mut out = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    /// Cell position of the first occurrence of ASCII-ish `needle` (matched cell by cell).
    pub fn find(buf: &Buffer, needle: &str) -> Option<(u16, u16)> {
        let chars: Vec<String> = needle.chars().map(String::from).collect();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                let fits = chars.iter().enumerate().all(|(i, c)| {
                    let cx = x as usize + i;
                    cx < buf.area.width as usize && buf[(cx as u16, y)].symbol() == c
                });
                if fits {
                    return Some((x, y));
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::super::state::{ActiveView, BoardInspectorTab, BoardRow, ClickTarget, InboxTierTab};
    use super::super::text_input::TextInput;
    use super::test_support::{NOW, app, capsule, draw, find, message, question, screen, snapshot};
    use super::{bottom_anchored_scroll, question_detail_lines, question_row, truncate, wrap_text};
    use estado_core::domain::{Question, QuestionState};
    use ratatui::text::Line;

    fn line_text(line: &Line<'_>) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    #[test]
    fn blocking_badge_follows_priority_not_stored_flag() {
        // D47: only P0 pages the human; a stale `blocking: true` on a P2 question is ignored.
        let p0 = question(71, QuestionState::Open, 0, "Ship tonight?");
        let p2 = Question {
            blocking: true,
            ..question(72, QuestionState::Open, 2, "Rename later?")
        };
        assert!(line_text(&question_row(&p0, false)).contains("BLOCKING"));
        assert!(!line_text(&question_row(&p2, false)).contains("BLOCKING"));
        assert!(line_text(&question_row(&p0, true)).contains("answering…"));

        let app = app();
        let snap = snapshot(false);
        let detail = |q: &Question| {
            question_detail_lines(&app, &snap, q, 100)
                .iter()
                .map(line_text)
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(detail(&p0).contains("BLOCKING"));
        assert!(!detail(&p2).contains("BLOCKING"));
    }

    #[test]
    fn renders_all_seven_views_with_sidebar() {
        let expectations: [(ActiveView, &[&str]); 7] = [
            (
                ActiveView::Overview,
                &[
                    "MILESTONES",
                    "MS4",
                    "E8",
                    "ETA",
                    "~21m–35m",
                    "540/560 pts",
                    "CRITICAL PATH",
                    "138 → 140",
                    "NEXT DELIVERABLE",
                ],
            ),
            (
                ActiveView::Board,
                &[
                    "IN PROGRESS",
                    "PENDING",
                    "138",
                    "138.1",
                    "@claude-owl",
                    "Details",
                    "Capsule",
                    "DESCRIPTION",
                ],
            ),
            (
                ActiveView::Inbox,
                &[
                    "Blocking",
                    "Q71",
                    "BLOCKING",
                    "RECOMMENDED PICK",
                    "Accept pick",
                    "Mentions 1",
                ],
            ),
            (
                ActiveView::Rooms,
                &["#general", "planning", "Subscribed:", "@maya"],
            ),
            (
                ActiveView::Decisions,
                &[
                    "D44",
                    "RATIONALE",
                    "ALTERNATIVES NOT TAKEN",
                    "Client-side slug file",
                ],
            ),
            (
                ActiveView::Timeline,
                &["task.progress", "views compile", "decision.recorded"],
            ),
            (
                ActiveView::Party,
                &[
                    "Awaiting approval",
                    "@maya/agy-owl",
                    "cargo install",
                    "5h",
                    "7d",
                    "listening",
                ],
            ),
        ];
        for (view, needles) in expectations {
            let mut app = app();
            app.active_view = view;
            let s = screen(&draw(&mut app, 170, 46));
            for needle in needles {
                assert!(s.contains(needle), "{view:?} view missing {needle:?}:\n{s}");
            }
            assert!(s.contains("PROJECTS (2)"), "{view:?} missing sidebar");
        }
    }

    #[test]
    fn header_buttons_and_sidebar_register_click_targets() {
        let mut app = app();
        let buf = draw(&mut app, 150, 40);
        let s = screen(&buf);
        assert!(s.contains("● LIVE"));
        assert!(s.contains("1Q"), "project Q# badge:\n{s}");
        assert!(s.contains("1/5"), "project done/total badge");

        let at =
            |needle: &str| find(&buf, needle).unwrap_or_else(|| panic!("{needle} not on screen"));
        let (x, y) = at("[Ctrl+K] Jump");
        assert_eq!(app.hit_test(x + 1, y), Some(ClickTarget::OpenQuickJump));
        let (x, y) = at("[?] Help");
        assert_eq!(app.hit_test(x, y), Some(ClickTarget::OpenHelp));
        let (x, y) = at("[L] Human Login");
        assert_eq!(app.hit_test(x, y), Some(ClickTarget::TriggerHumanLogin));
        let (x, y) = at("local");
        assert_eq!(app.hit_test(x, y), Some(ClickTarget::OpenServerSwitcher));
        let (x, y) = at("Voxel");
        assert_eq!(app.hit_test(x, y), Some(ClickTarget::SelectProject(1)));
        let (x, y) = at("6 Timeline");
        assert_eq!(
            app.hit_test(x, y),
            Some(ClickTarget::SelectView(ActiveView::Timeline))
        );
        let (x, y) = at("b hide");
        assert_eq!(app.hit_test(x, y), Some(ClickTarget::ToggleSidebar));
    }

    #[test]
    fn view_badges_reflect_blocking_unread_and_approvals() {
        let mut app = app();
        let buf = draw(&mut app, 150, 40);
        let row_of = |needle: &str| {
            let (_, y) = find(&buf, needle).expect(needle);
            screen(&buf)
                .lines()
                .nth(y as usize)
                .unwrap_or_default()
                .to_string()
        };
        assert!(row_of("3 Needs You").contains(" 1 "), "blocking badge");
        assert!(
            row_of("4 Rooms").contains(" 2 "),
            "unread badge (mention + reply)"
        );
        assert!(row_of("7 Party").contains("! 1"), "awaiting approval badge");
    }

    #[test]
    fn board_rows_and_inspector_tabs_are_clickable() {
        let mut app = app();
        app.active_view = ActiveView::Board;
        let buf = draw(&mut app, 150, 40);
        let rows = app.board_rows();

        let (x, y) = find(&buf, "139").expect("task 139 row");
        let Some(ClickTarget::SelectListRow(i)) = app.hit_test(x, y) else {
            panic!("task row not clickable");
        };
        assert!(matches!(rows[i], BoardRow::TaskRow { .. }));

        let (x, y) = find(&buf, "PENDING").expect("pending header");
        assert!(!matches!(
            app.hit_test(x, y),
            Some(ClickTarget::SelectListRow(_))
        ));

        let (x, y) = find(&buf, "Capsule").expect("capsule tab");
        assert_eq!(
            app.hit_test(x, y),
            Some(ClickTarget::SelectBoardInspectorTab(
                BoardInspectorTab::Capsule
            ))
        );
    }

    #[test]
    fn board_inspector_capsule_and_chat_tabs() {
        let mut app = app();
        app.active_view = ActiveView::Board;
        app.board_inspector_tab = BoardInspectorTab::Capsule;
        let s = screen(&draw(&mut app, 150, 40));
        assert!(s.contains("Loading capsule"));

        app.active_capsule_task_id = Some("tsk_138".into());
        app.active_capsule = Some(capsule());
        let s = screen(&draw(&mut app, 150, 40));
        for needle in [
            "LAST CHECKPOINT",
            "Views compile; tests next",
            "GOAL",
            "passing",
            "REMAINING",
            "PITFALLS",
        ] {
            assert!(s.contains(needle), "capsule missing {needle}:\n{s}");
        }

        app.board_inspector_tab = BoardInspectorTab::Chat;
        app.active_entity_key = Some("task:tsk_138".into());
        app.active_entity_messages = vec![message(
            1,
            super::test_support::AGENT_A,
            "Pushing views now",
        )];
        let s = screen(&draw(&mut app, 150, 40));
        assert!(s.contains("Chat (1)"));
        assert!(s.contains("Pushing views now"));
        assert!(s.contains("🤖"));
    }

    #[test]
    fn inbox_tiers_switch_and_list_items() {
        let mut app = app();
        app.active_view = ActiveView::Inbox;
        let buf = draw(&mut app, 150, 40);
        let (x, y) = find(&buf, "Ready & FYI").expect("ready tab");
        assert_eq!(
            app.hit_test(x, y),
            Some(ClickTarget::SelectInboxTier(InboxTierTab::ReadyFyi))
        );

        app.inbox_tier = InboxTierTab::ReadyFyi;
        app.clamp_all_selections();
        let s = screen(&draw(&mut app, 150, 40));
        assert!(s.contains("Scaffold is green"));
        assert!(s.contains("#general"));
        assert!(s.contains("y acknowledge"));

        app.inbox_tier = InboxTierTab::Background;
        app.clamp_all_selections();
        let s = screen(&draw(&mut app, 150, 40));
        assert!(s.contains("patrol"));
    }

    #[test]
    fn inspector_scroll_is_clamped_and_hints_follow_focus() {
        use super::super::state::FocusZone;
        let mut app = app();
        app.active_view = ActiveView::Inbox;
        let s = screen(&draw(&mut app, 150, 40));
        assert!(s.contains("→/Enter details"), "list-focused hint:\n{s}");

        app.focus = FocusZone::MainSecondary;
        app.inspector_scroll = u16::MAX; // e.g. `G` or a long wheel spin
        let s = screen(&draw(&mut app, 150, 24));
        assert!(
            app.inspector_scroll < 100,
            "clamped to content, got {}",
            app.inspector_scroll
        );
        assert!(
            s.contains("DISCUSSION"),
            "end of the question stays visible:\n{s}"
        );
        assert!(
            s.contains("←/Esc back to list"),
            "detail-focused hint:\n{s}"
        );

        // Chat panes: scrolling up past the oldest message is clamped too.
        app.active_view = ActiveView::Rooms;
        app.inspector_scroll = u16::MAX;
        let s = screen(&draw(&mut app, 150, 40));
        assert!(app.inspector_scroll < 100);
        assert!(
            s.contains("When agents reconnect"),
            "oldest message visible:\n{s}"
        );
    }

    #[test]
    fn mentions_have_their_own_inbox_tab() {
        let mut app = app();
        app.active_view = ActiveView::Inbox;
        let buf = draw(&mut app, 150, 40);
        let s = screen(&buf);
        assert!(
            !s.contains("Mentions & alerts"),
            "mentions no longer mixed into Blocking:\n{s}"
        );
        let (x, y) = find(&buf, "Mentions 1").expect("mentions tab with count");
        assert_eq!(
            app.hit_test(x + 1, y),
            Some(ClickTarget::SelectInboxTier(InboxTierTab::Mentions))
        );

        app.inbox_tier = InboxTierTab::Mentions;
        app.clamp_all_selections();
        let s = screen(&draw(&mut app, 150, 40));
        assert!(s.contains("can you take #143?"), "mention listed:\n{s}");
        assert!(s.contains("c reply"), "reply hint:\n{s}");

        app.inbox_tier = InboxTierTab::ReadyFyi;
        app.clamp_all_selections();
        let s = screen(&draw(&mut app, 150, 40));
        assert!(
            !s.contains("can you take #143?"),
            "mention excluded from Ready & FYI"
        );
        assert!(s.contains("Scaffold is green"));
    }

    #[test]
    fn rooms_and_threads_are_clickable_with_bottom_anchored_chat() {
        let mut app = app();
        app.active_view = ActiveView::Rooms;
        let buf = draw(&mut app, 150, 40);
        let s = screen(&buf);
        assert!(s.contains("🤖"), "agent icon:\n{s}");
        assert!(s.contains("Found it:"));

        let (x, y) = find(&buf, "▸ #general").expect("room row");
        assert_eq!(app.hit_test(x, y), Some(ClickTarget::SelectRoom(0)));
        let (x, y) = find(&buf, "Tasks & Items").expect("virtual room row");
        assert_eq!(app.hit_test(x, y), Some(ClickTarget::SelectRoom(1)));

        // Entity threads live in the virtual "Tasks & Items" room and get entity titles.
        app.room_idx = 1;
        app.clamp_all_selections();
        let s = screen(&draw(&mut app, 150, 40));
        assert!(
            s.contains("Task #138 Build full"),
            "entity thread title:\n{s}"
        );
        app.room_idx = 0;
        app.clamp_all_selections();
        let buf = draw(&mut app, 150, 40);
        let (x, y) = find(&buf, "1m planning").expect("thread row");
        assert_eq!(app.hit_test(x, y), Some(ClickTarget::SelectThread(0)));

        // Narrow layout (2 columns) still renders all three panes.
        let s = screen(&draw(&mut app, 84, 30));
        assert!(s.contains("Rooms"));
        assert!(s.contains("Found it:"));
    }

    #[test]
    fn narrow_tiny_and_loading_states_do_not_panic() {
        for view in ActiveView::ALL {
            let mut app = app();
            app.active_view = view;
            // #161: 80 columns collapse the sidebar into the one-line view bar.
            let buf = draw(&mut app, 80, 24);
            let s = screen(&buf);
            assert!(
                !s.contains("PROJECTS (2)"),
                "sidebar collapsed at 80 cols:\n{s}"
            );
            assert!(row_text(&buf, 1).contains(view.label()), "view bar:\n{s}");
            let _ = draw(&mut app, 60, 12);
            let s = screen(&draw(&mut app, 20, 5));
            assert!(s.contains("enlarge"));
        }
        let mut loading = super::super::state::TuiApp::new(false);
        loading.now_ms_override = Some(NOW);
        let s = screen(&draw(&mut loading, 100, 30));
        assert!(s.contains("Connecting to No project selected"));
    }

    #[test]
    fn banners_show_errors_status_and_pause() {
        let mut app = app();
        app.last_error = Some("connection   refused".into());
        let s = screen(&draw(&mut app, 120, 30));
        assert!(s.contains("⚠ connection refused"));

        app.last_error = None;
        app.status_banner = Some(("Task 138 started".into(), NOW - 1_000));
        let s = screen(&draw(&mut app, 120, 30));
        assert!(s.contains("✓ Task 138 started"));

        app.status_banner = Some(("stale".into(), NOW - 60_000));
        app.apply_snapshot(snapshot(true));
        let s = screen(&draw(&mut app, 120, 30));
        assert!(!s.contains("stale"));
        assert!(s.contains("PAUSED"));
        assert!(s.contains("Emergency brake drill"));
    }

    #[test]
    fn wrap_truncate_and_scroll_helpers() {
        assert_eq!(wrap_text("hello world foo", 11), vec!["hello world", "foo"]);
        assert_eq!(wrap_text("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert_eq!(wrap_text("a\n\nb", 10), vec!["a", "", "b"]);
        assert_eq!(truncate("abcdef", 4), "abc…");
        assert_eq!(truncate("abc", 4), "abc");
        assert_eq!(bottom_anchored_scroll(30, 10, 0), 20);
        assert_eq!(bottom_anchored_scroll(30, 10, 5), 15);
        assert_eq!(bottom_anchored_scroll(5, 10, 0), 0);
        assert_eq!(bottom_anchored_scroll(30, 10, 99), 0);
    }

    #[test]
    fn rooms_renders_docked_reply_bar_with_multiline_toggle() {
        let mut app = app();
        app.active_view = ActiveView::Rooms;
        let buf = draw(&mut app, 140, 34);
        let s = screen(&buf);
        assert!(s.contains("Reply (c · click)"), "docked reply bar:\n{s}");
        assert!(s.contains("[1-line]"), "single-line default badge:\n{s}");
        let (bx, by) = find(&buf, "[1-line]").expect("mode badge found");
        assert_eq!(
            app.hit_test(bx + 1, by),
            Some(ClickTarget::ToggleInlineMultiline)
        );
        let (rx, ry) = find(&buf, "Write a reply").expect("composer input found");
        assert_eq!(
            app.hit_test(rx + 1, ry),
            Some(ClickTarget::FocusInlineComposer)
        );

        app.inline_composer.focused = true;
        app.inline_composer.multiline = true;
        app.inline_composer.drafts.insert(
            "thread:thr_planning".into(),
            TextInput::new("first line\nsecond line"),
        );
        let s = screen(&draw(&mut app, 140, 34));
        assert!(s.contains("[Multiline]"), "multiline badge:\n{s}");
        assert!(s.contains("first line"), "first draft line:\n{s}");
        assert!(s.contains("second line"), "second draft line:\n{s}");
        assert!(s.contains("Ctrl+S send"), "multiline send hint:\n{s}");
    }

    #[test]
    fn overview_draws_braille_burnup_and_smooth_meters() {
        let mut app = app();
        app.active_view = ActiveView::Overview;
        let s = screen(&draw(&mut app, 140, 40));
        let has_braille = s.chars().any(|c| ('\u{2801}'..='\u{28FF}').contains(&c));
        let burnup_points = app
            .snapshot
            .as_ref()
            .and_then(|s| s.metrics.burnup.as_ref())
            .map_or(0, |b| b.points.len());
        assert!(burnup_points < 2 || has_braille, "burn-up chart:\n{s}");
        assert!(
            !s.contains('░'),
            "flat track replaced by smooth meter:\n{s}"
        );
    }

    // -- #157 theme: light/dark contrast, rounded borders, single composer frame -------------

    use super::super::state::{FocusZone, JumpTarget, OverlayState, QuickJumpEntry};
    use ratatui::buffer::Buffer;
    use ratatui::style::{Color, Modifier};

    /// Effective (fg, bg) of a cell as the terminal shows it: `Reset` means the terminal's own
    /// default fg/bg (which differ from each other), and `REVERSED` swaps the two.
    fn effective_colors(buf: &Buffer, x: u16, y: u16) -> (String, String) {
        let cell = &buf[(x, y)];
        let name = |c: Color, default: &str| {
            if c == Color::Reset {
                default.to_string()
            } else {
                format!("{c:?}")
            }
        };
        let fg = name(cell.fg, "default-fg");
        let bg = name(cell.bg, "default-bg");
        if cell.modifier.contains(Modifier::REVERSED) {
            (bg, fg)
        } else {
            (fg, bg)
        }
    }

    /// Every non-blank cell of the row containing `needle` must have fg != bg and must not be
    /// `DarkGray` text (unreadable on dark terminals and on the old `DarkGray` selection bar).
    fn assert_row_readable(buf: &Buffer, needle: &str) {
        let (_, y) = find(buf, needle).unwrap_or_else(|| panic!("{needle} not on screen"));
        for x in 0..buf.area.width {
            let cell = &buf[(x, y)];
            if cell.symbol().trim().is_empty() {
                continue;
            }
            let (fg, bg) = effective_colors(buf, x, y);
            assert_ne!(fg, bg, "cell ({x},{y}) {:?} invisible", cell.symbol());
            assert_ne!(
                cell.fg,
                Color::DarkGray,
                "cell ({x},{y}) uses DarkGray text"
            );
        }
    }

    fn selected_row_y(buf: &Buffer) -> u16 {
        find(buf, "▸ ").expect("selection marker").1
    }

    #[test]
    fn selected_rows_keep_metadata_readable_in_every_list() {
        let mut app = app();
        app.focus = FocusZone::MainList;
        for view in [
            ActiveView::Board,
            ActiveView::Rooms,
            ActiveView::Inbox,
            ActiveView::Decisions,
            ActiveView::Timeline,
            ActiveView::Party,
        ] {
            app.active_view = view;
            let buf = draw(&mut app, 140, 34);
            // The first "▸ " marker is the sidebar's active view; the list selection follows.
            let s = screen(&buf);
            let rows: Vec<&str> = s.lines().collect();
            let y = rows
                .iter()
                .enumerate()
                .filter(|(_, r)| r.contains("▸ "))
                .map(|(y, _)| y)
                .next_back()
                .unwrap_or_else(|| panic!("{view:?}: no selected row\n{s}"));
            let row: String = rows[y].chars().skip(30).take(20).collect();
            assert_row_readable(&buf, row.trim());
        }
    }

    #[test]
    fn selected_board_row_metadata_is_not_dark_gray_on_dark_gray() {
        let mut app = app();
        app.active_view = ActiveView::Board;
        app.focus = FocusZone::MainList;
        let buf = draw(&mut app, 140, 34);
        let y = selected_row_y(&buf);
        let mut checked = 0;
        for x in 30..buf.area.width {
            let cell = &buf[(x, y)];
            if cell.symbol() == "%" {
                // The `NN%` progress cell is metadata; it must contrast with the selection bar.
                let (fg, bg) = effective_colors(&buf, x, y);
                assert_ne!(fg, bg);
                assert_ne!((cell.fg, cell.bg), (Color::DarkGray, Color::DarkGray));
                checked += 1;
            }
        }
        assert!(checked > 0, "no % metadata on the selected row");
    }

    #[test]
    fn sidebar_and_quick_jump_selection_stay_readable() {
        let mut app = app();
        app.focus = FocusZone::SidebarProjects;
        let buf = draw(&mut app, 140, 34);
        assert!(
            !screen(&buf).contains("‹focus›"),
            "ad-hoc focus text removed"
        );
        assert_row_readable(&buf, "Estado");

        app.overlay = OverlayState::QuickJump {
            query: TextInput::default(),
            results: vec![QuickJumpEntry {
                kind: "task".into(),
                label: "Theme the TUI".into(),
                detail: "#157 in progress metadata".into(),
                target: JumpTarget::Task("tsk_157".into()),
            }],
            selected: 0,
            loading: false,
        };
        let buf = draw(&mut app, 140, 34);
        assert_row_readable(&buf, "Theme the TUI");
    }

    #[test]
    fn panels_and_modals_use_rounded_borders() {
        let mut app = app();
        for view in ActiveView::ALL {
            app.active_view = view;
            let s = screen(&draw(&mut app, 140, 34));
            // A pane meeting the sidebar wall below the Inbox tabs gets `├`, not `╭` (#167).
            assert!(s.contains('╭') || s.contains('╮'), "{view:?} rounded:\n{s}");
            assert!(
                !s.contains('┌') && !s.contains('┘'),
                "{view:?} square:\n{s}"
            );
        }
        app.overlay = OverlayState::Help;
        let s = screen(&draw(&mut app, 140, 34));
        assert!(!s.contains('┌'), "help modal square:\n{s}");
    }

    #[test]
    fn sidebar_focus_uses_accent_border_like_main_panes() {
        let mut app = app();
        // The sidebar divider is also the Board list's left wall (#167), so look while neither
        // the sidebar nor the list has focus.
        app.focus = FocusZone::MainSecondary;
        let buf = draw(&mut app, 140, 34);
        let border_x = 27;
        assert_ne!(buf[(border_x, 5)].fg, super::theme::palette().accent);
        app.focus = FocusZone::SidebarProjects;
        let buf = draw(&mut app, 140, 34);
        assert_eq!(buf[(border_x, 5)].symbol(), "│");
        assert_eq!(buf[(border_x, 5)].fg, super::theme::palette().accent);
    }

    // -- #159: spatial focus in Rooms ------------------------------------------------------------

    #[test]
    fn rooms_column_highlights_when_focused_and_footer_lists_room_keys() {
        let mut app = app();
        app.active_view = ActiveView::Rooms;
        app.focus = FocusZone::MainList;
        let buf = draw(&mut app, 150, 40);
        let (x, y) = find(&buf, "─ Rooms ").expect("rooms column title");
        let left_border = |buf: &Buffer| buf[(x.saturating_sub(1), y + 2)].fg;
        assert_ne!(left_border(&buf), super::theme::palette().border_focus);

        app.focus = FocusZone::RoomsList;
        let buf = draw(&mut app, 150, 40);
        assert_eq!(buf[(x.saturating_sub(1), y + 2)].symbol(), "│");
        assert_eq!(left_border(&buf), super::theme::palette().border_focus);
        let s = screen(&buf);
        for hint in [
            "←/→ columns",
            "↑/↓ move",
            "Enter open",
            "Esc back",
            "n new thread",
            "N new room",
        ] {
            assert!(s.contains(hint), "footer missing {hint:?}:\n{s}");
        }
    }

    #[test]
    fn tasks_and_items_room_sits_last_below_a_divider() {
        let mut app = app();
        app.active_view = ActiveView::Rooms;
        let buf = draw(&mut app, 150, 40);
        let (gx, gy) = find(&buf, "▸ #general").expect("real room row");
        let (vx, vy) = find(&buf, "Tasks & Items").expect("virtual room");
        assert_eq!(vx, gx + 2, "same column");
        assert_eq!(
            vy,
            gy + 2,
            "one divider row between real rooms and Tasks & Items"
        );
        let divider: String = (gx..gx + 6).map(|cx| buf[(cx, vy - 1)].symbol()).collect();
        assert_eq!(divider, "──────", "divider above Tasks & Items");
        assert_eq!(app.hit_test(vx, vy), Some(ClickTarget::SelectRoom(1)));
        // #161: only the column's own background region (focus / wheel) lies under it.
        assert_eq!(
            app.hit_test(gx, vy - 1),
            Some(ClickTarget::Pane(super::super::state::FocusZone::RoomsList)),
            "the divider selects no room"
        );
    }

    #[test]
    fn messages_pane_title_names_the_chat_keys() {
        let mut app = app();
        app.active_view = ActiveView::Rooms;
        app.focus = FocusZone::MainSecondary;
        let s = screen(&draw(&mut app, 150, 40));
        assert!(s.contains("Enter reply"), "messages bottom title:\n{s}");
        assert!(s.contains("Esc back"), "messages bottom title:\n{s}");
    }

    #[test]
    fn drawing_a_narrow_terminal_moves_focus_off_hidden_panes() {
        let mut app = app();
        app.focus = FocusZone::SidebarProjects;
        let _ = draw(&mut app, 60, 24);
        assert_eq!(
            app.focus,
            FocusZone::MainList,
            "sidebar is not drawn at 60 cols"
        );

        // A reply box with no room to render loses focus instead of swallowing keys unseen.
        app.active_view = ActiveView::Rooms;
        app.focus = FocusZone::MainSecondary;
        app.inline_composer.focused = true;
        let _ = draw(&mut app, 140, 34);
        assert!(app.inline_composer.focused, "drawn: keeps focus");
        let _ = draw(&mut app, 80, 10);
        assert!(!app.inline_composer.focused, "not drawn: focus released");
    }

    #[test]
    fn docked_reply_bar_has_no_nested_frame() {
        let mut app = app();
        app.active_view = ActiveView::Rooms;
        for focused in [false, true] {
            app.inline_composer.focused = focused;
            let buf = draw(&mut app, 140, 34);
            let needle = if focused { "Reply to" } else { "Reply (c" };
            let (x, y) = find(&buf, needle).expect("reply bar title");
            // The dock row only carries a separator: no nested box corners around it.
            for cx in 0..buf.area.width {
                let sym = buf[(cx, y)].symbol();
                assert!(
                    !["┌", "┐", "╭", "╮"].contains(&sym),
                    "nested composer frame at ({cx},{y}) near {x}:\n{}",
                    screen(&buf)
                );
            }
        }
    }

    // -- #165 theme presets ------------------------------------------------------------------

    #[test]
    fn header_names_the_active_theme_preset() {
        use super::super::theme::Preset;
        let mut app = app();
        let s = screen(&draw(&mut app, 150, 40));
        let header = s.lines().next().unwrap_or_default().to_string();
        assert!(header.contains("Terminal Default"), "{header}");
        app.theme = Preset::TokyoNight;
        let s = screen(&draw(&mut app, 150, 40));
        let header = s.lines().next().unwrap_or_default().to_string();
        assert!(header.contains("Tokyo Night"), "{header}");
        assert!(!header.contains("Terminal Default"), "{header}");
    }

    #[test]
    fn true_colour_preset_repaints_the_whole_frame() {
        use super::super::theme::Preset;
        let mut app = app();
        app.theme = Preset::Dracula;
        let p = Preset::Dracula.palette();
        let buf = draw(&mut app, 140, 34);
        for cell in &buf.content {
            assert!(
                matches!(cell.fg, Color::Rgb(..)) && matches!(cell.bg, Color::Rgb(..)),
                "cell {:?} kept a terminal colour: {:?}/{:?}",
                cell.symbol(),
                cell.fg,
                cell.bg
            );
        }
        let painted = buf.content.iter().filter(|c| c.bg == p.bg).count();
        assert!(painted > buf.content.len() / 2, "background painted");
        // The focused selection bar uses the preset's colours.
        let y = selected_row_y(&buf);
        assert!(
            (0..buf.area.width).any(|cx| buf[(cx, y)].bg == p.selection_bg),
            "selection bar in Dracula purple"
        );
        // Terminal Default keeps the terminal's own colours.
        app.theme = Preset::TerminalDefault;
        let buf = draw(&mut app, 140, 34);
        assert!(buf.content.iter().any(|c| c.bg == Color::Reset));
    }

    // -- #167 abtop polish: shared walls, border metadata, gradients, sparklines --------------

    fn row_text(buf: &Buffer, y: u16) -> String {
        (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
    }

    /// Column of `needle` (matched cell by cell) on row `y`.
    fn find_in_row(buf: &Buffer, y: u16, needle: &str) -> (u16, u16) {
        let chars: Vec<String> = needle.chars().map(String::from).collect();
        let x = (0..buf.area.width)
            .find(|&x| {
                chars.iter().enumerate().all(|(i, c)| {
                    let cx = x as usize + i;
                    cx < buf.area.width as usize && buf[(cx as u16, y)].symbol() == c
                })
            })
            .unwrap_or_else(|| panic!("{needle:?} not on row {y}"));
        (x, y)
    }

    #[test]
    fn side_by_side_panes_share_a_single_wall() {
        for view in ActiveView::ALL {
            let mut app = app();
            app.active_view = view;
            let buf = draw(&mut app, 170, 46);
            let s = screen(&buf);
            for (y, row) in s.lines().enumerate() {
                for double in ["││", "╮╭", "╯╰", "┤├"] {
                    assert!(
                        !row.contains(double),
                        "{view:?} row {y} has a double wall {double:?}:\n{s}"
                    );
                }
            }
        }
        // Board: the list and inspector meet on one T-junctioned wall.
        let mut app = app();
        app.active_view = ActiveView::Board;
        let buf = draw(&mut app, 150, 40);
        let (_, y) = find(&buf, "─ Board ").expect("board title");
        let top = row_text(&buf, y);
        assert!(top.contains('┬'), "top junction:\n{top}");
        let bottom = row_text(&buf, buf.area.height - 2);
        assert!(bottom.contains('┴'), "bottom junction:\n{bottom}");
        // The sidebar's divider is the main pane's left wall.
        let wall_x = top
            .chars()
            .position(|c| c == '╭')
            .expect("main pane corner") as u16;
        assert_eq!(buf[(wall_x, y + 3)].symbol(), "│");
        assert_ne!(buf[(wall_x - 1, y + 3)].symbol(), "│", "no second wall");

        // Narrow terminals stack list over detail: one titled row wall, not `╯` over `╭`.
        for (view, title) in [
            (ActiveView::Board, "─ #138 Inspector "),
            (ActiveView::Decisions, "─ Decision "),
            (ActiveView::Rooms, "─ #general "),
        ] {
            app.active_view = view;
            let buf = draw(&mut app, 84, 30);
            let (x, y) = find(&buf, title).unwrap_or_else(|| panic!("{title}"));
            let wall = row_text(&buf, y);
            let above = row_text(&buf, y - 1);
            assert!(
                wall.contains('┤') && !above.contains('╯') && !above.contains('╰'),
                "{view:?} stacked wall at {x},{y}:\n{}",
                screen(&buf)
            );
            assert_eq!(
                buf[(x - 1, y)].symbol(),
                "├",
                "{view:?} joins the left wall"
            );
        }
    }

    #[test]
    fn counts_and_filters_sit_right_aligned_in_the_top_border() {
        let mut app = app();
        app.active_view = ActiveView::Board;
        let buf = draw(&mut app, 150, 40);
        let (_, y) = find(&buf, "─ Board ").expect("board title");
        let top = row_text(&buf, y);
        assert!(
            !top.contains("Board ·"),
            "count moved out of the title:\n{top}"
        );
        let meta = top.find("open / ").expect("open count in the border");
        assert!(meta > top.find("─ Board ").unwrap_or(0) + 10, "{top}");
        assert!(
            top.contains("[open] ─┬"),
            "flush right against the wall:\n{top}"
        );

        // Key hints sit right-aligned on the bottom border.
        let bottom = row_text(&buf, buf.area.height - 2);
        assert!(bottom.contains("c chat ─╯"), "inspector hints:\n{bottom}");

        app.active_view = ActiveView::Party;
        let buf = draw(&mut app, 170, 46);
        let s = screen(&buf);
        assert!(s.contains("2 agents ─┬"), "party count right-aligned:\n{s}");
        assert!(!s.contains("Party ·"), "{s}");

        app.active_view = ActiveView::Rooms;
        let buf = draw(&mut app, 150, 40);
        let s = screen(&buf);
        assert!(s.contains(" 2 ─┬"), "rooms count right-aligned:\n{s}");
        assert!(
            s.contains("1 threads ─┬"),
            "thread count right-aligned:\n{s}"
        );
        // #161: the `idx/total` counter follows the hints.
        assert!(
            s.contains("N new room · 1/2 ─┴"),
            "rooms hint on the bottom border:\n{s}"
        );
    }

    /// Colours of the filled cells (`█` or partial eighth blocks) of the longest bar on screen.
    fn longest_bar_colours(buf: &Buffer) -> Vec<Color> {
        let filled = |sym: &str| !sym.is_empty() && "█▏▎▍▌▋▊▉".contains(sym);
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .filter(|&x| filled(buf[(x, y)].symbol()))
                    .map(|x| buf[(x, y)].fg)
                    .collect::<Vec<_>>()
            })
            .max_by_key(Vec::len)
            .unwrap_or_default()
    }

    #[test]
    fn progress_and_quota_bars_are_gradients_in_every_preset() {
        use super::super::theme::Preset;
        for preset in [Preset::TerminalDefault, Preset::Dracula, Preset::Light] {
            let mut app = app();
            app.theme = preset;
            app.active_view = ActiveView::Overview;
            let cells = longest_bar_colours(&draw(&mut app, 140, 40));
            assert!(cells.len() >= 3, "{preset:?}: no progress bar");
            assert_ne!(
                cells.first(),
                cells.last(),
                "{preset:?}: progress bar is one flat colour {cells:?}"
            );

            app.active_view = ActiveView::Party;
            let buf = draw(&mut app, 170, 46);
            // The unselected agent's row: the focused selection bar recolours its own row.
            let y = (0..buf.area.height)
                .find(|&y| {
                    let row = row_text(&buf, y);
                    row.contains("@maya/agy-owl") && row.contains("5h")
                })
                .expect("agent row");
            // Only the 5h bar (80% left), between its label and the 7d one.
            let (from, _) = find_in_row(&buf, y, "5h");
            let (to, _) = find_in_row(&buf, y, "7d");
            let quota: Vec<Color> = (from..to)
                .filter(|&x| buf[(x, y)].symbol() == "█")
                .map(|x| buf[(x, y)].fg)
                .collect();
            assert!(quota.len() >= 3, "{preset:?}: quota bar cells {quota:?}");
            assert_ne!(quota.first(), quota.last(), "{preset:?}: flat quota bar");
        }
    }

    #[test]
    fn party_rows_and_inspector_show_activity_sparklines() {
        let mut app = app();
        app.active_view = ActiveView::Party;
        app.party_state.select(Some(0));
        let buf = draw(&mut app, 170, 46);
        let s = screen(&buf);
        let braille = |c: char| ('\u{2801}'..='\u{28FF}').contains(&c);
        let row = s
            .lines()
            .find(|l| l.contains("@maya/claude-owl"))
            .expect("agent row");
        assert!(row.chars().any(braille), "row sparkline:\n{row}");
        // @maya/agy-owl has no events in the snapshot: a flat, empty baseline.
        let idle = s
            .lines()
            .find(|l| l.contains("@maya/agy-owl ") && !l.contains("⚠"))
            .expect("idle agent row");
        assert!(!idle.chars().any(braille), "no invented activity:\n{idle}");
        assert!(s.contains("ACTIVITY"), "inspector chart section:\n{s}");
    }

    // -- #158 real terminal cursor ----------------------------------------------------------

    fn focused_reply(app: &mut super::TuiApp, text: &str, multiline: bool) {
        app.active_view = ActiveView::Rooms;
        app.focus = FocusZone::MainSecondary;
        app.inline_composer.focused = true;
        app.inline_composer.multiline = multiline;
        app.inline_composer
            .drafts
            .insert("thread:thr_planning".into(), TextInput::new(text));
    }

    #[test]
    fn focused_reply_box_puts_the_real_cursor_at_the_caret() {
        use super::test_support::draw_with_cursor;
        let mut app = app();
        focused_reply(&mut app, "héllo wörld", false);
        let (buf, cursor) = draw_with_cursor(&mut app, 140, 34);
        let s = screen(&buf);
        assert!(!s.contains('▏'), "no fake caret glyph:\n{s}");
        let (x, y) = find(&buf, "héllo wörld").expect("draft drawn");
        assert_eq!(cursor, Some((x + 11, y)), "after the last char:\n{s}");
        app.inline_composer
            .input_mut("thread:thr_planning")
            .set_cursor(6);
        assert_eq!(draw_with_cursor(&mut app, 140, 34).1, Some((x + 6, y)));

        // Unfocused, or covered by a modal: no cursor.
        app.inline_composer.focused = false;
        assert_eq!(draw_with_cursor(&mut app, 140, 34).1, None);
        app.inline_composer.focused = true;
        app.overlay = OverlayState::Help;
        assert_eq!(draw_with_cursor(&mut app, 140, 34).1, None);
    }

    #[test]
    fn long_one_line_reply_scrolls_and_keeps_the_cursor_inside_the_box() {
        use super::test_support::draw_with_cursor;
        let mut app = app();
        let long = format!("{}END", "a".repeat(300));
        focused_reply(&mut app, &long, false);
        let (buf, cursor) = draw_with_cursor(&mut app, 140, 34);
        let (x, y) = find(&buf, "aEND").expect("tail of the draft visible");
        assert_eq!(cursor, Some((x + 4, y)), "{}", screen(&buf));
        assert!(x + 4 < 140);
    }

    #[test]
    fn multiline_reply_cursor_follows_lines() {
        use super::test_support::draw_with_cursor;
        let mut app = app();
        focused_reply(&mut app, "first line\nsecond line", true);
        let (buf, cursor) = draw_with_cursor(&mut app, 140, 34);
        let (x1, y1) = find(&buf, "first line").expect("line 1");
        let (x2, y2) = find(&buf, "second line").expect("line 2");
        assert_eq!((x1, y1 + 1), (x2, y2), "{}", screen(&buf));
        assert_eq!(cursor, Some((x2 + 11, y2)));
        app.inline_composer
            .input_mut("thread:thr_planning")
            .set_cursor(3);
        assert_eq!(draw_with_cursor(&mut app, 140, 34).1, Some((x1 + 3, y1)));
    }

    #[test]
    fn sending_reply_says_so_and_hides_the_cursor() {
        use super::super::state::{PendingSend, SendOrigin};
        use super::test_support::draw_with_cursor;
        let mut app = app();
        focused_reply(&mut app, "on its way", false);
        app.pending_sends.push(PendingSend {
            action_id: 7,
            origin: SendOrigin::Reply {
                draft_key: "thread:thr_planning".into(),
            },
            awaiting_step_up: false,
        });
        let (buf, cursor) = draw_with_cursor(&mut app, 140, 34);
        let s = screen(&buf);
        assert!(s.contains("Sending…"), "pending indicator:\n{s}");
        assert!(s.contains("on its way"), "text stays visible:\n{s}");
        assert_eq!(cursor, None, "read-only while sending");

        // A failed send shows its error on the box, on one line.
        app.pending_sends.clear();
        app.inline_composer.error = Some(("thread:thr_planning".into(), "HTTP 500 boom".into()));
        let s = screen(&draw(&mut app, 140, 34));
        assert!(s.contains("⚠ HTTP 500 boom"), "error on the box:\n{s}");
    }

    #[test]
    fn composer_and_quick_jump_put_the_cursor_in_their_input() {
        use super::super::state::ComposerKind;
        use super::test_support::draw_with_cursor;
        let mut app = app();
        app.overlay = OverlayState::composer(ComposerKind::NewTask, 2, "");
        if let OverlayState::Composer { ref mut input, .. } = app.overlay {
            input.insert_str("Ship it");
        }
        let (buf, cursor) = draw_with_cursor(&mut app, 120, 40);
        let (x, y) = find(&buf, "Ship it").expect("composer text");
        assert_eq!(cursor, Some((x + 7, y)), "{}", screen(&buf));

        // Sending: locked, titled, no cursor.
        if let OverlayState::Composer {
            ref mut pending, ..
        } = app.overlay
        {
            *pending = Some(1);
        }
        let (buf, cursor) = draw_with_cursor(&mut app, 120, 40);
        assert!(screen(&buf).contains("Sending…"), "{}", screen(&buf));
        assert_eq!(cursor, None);

        app.overlay = OverlayState::QuickJump {
            query: TextInput::new("zqx"),
            results: Vec::new(),
            selected: 0,
            loading: false,
        };
        let (buf, cursor) = draw_with_cursor(&mut app, 120, 40);
        let (x, y) = find(&buf, "zqx").expect("query drawn");
        assert_eq!(cursor, Some((x + 3, y)), "{}", screen(&buf));
        assert!(!screen(&buf).contains('▏'));
    }

    // -- #161 abtop polish: responsive layout, scrollbars, toasts, markdown, spinners ---------

    #[test]
    fn narrow_terminals_collapse_the_sidebar_into_a_one_line_view_bar() {
        let mut app = app();
        let buf = draw(&mut app, 100, 30);
        let s = screen(&buf);
        assert!(!s.contains("PROJECTS"), "sidebar auto-collapsed:\n{s}");
        let bar = row_text(&buf, 1);
        for needle in [
            "1 Overview",
            "2 Board",
            "3 Needs You•1",
            "4 Rooms•2",
            "5 Decisions",
            "6 Timeline",
            "7 Party!1",
        ] {
            assert!(bar.contains(needle), "view bar missing {needle:?}:\n{s}");
        }
        let (x, y) = find(&buf, "4 Rooms").expect("rooms tab");
        assert_eq!(
            app.hit_test(x, y),
            Some(ClickTarget::SelectView(ActiveView::Rooms))
        );
        // Still reachable on very narrow terminals: the active view keeps its name.
        let buf = draw(&mut app, 60, 24);
        let bar = row_text(&buf, 1);
        assert!(bar.contains("2 Board"), "active view named:\n{bar}");
        assert!(bar.contains("3•1") && bar.contains('7'), "{bar}");

        // Wide again: the sidebar is back and the bar is gone.
        let buf = draw(&mut app, 140, 40);
        assert!(screen(&buf).contains("PROJECTS (2)"));
        assert!(!row_text(&buf, 1).contains("1 Overview"));
    }

    /// Cells on column `x` between rows `y0..y1` that show a scrollbar thumb.
    fn thumb_rows(buf: &Buffer, x: u16, y0: u16, y1: u16) -> Vec<u16> {
        (y0..y1).filter(|&y| buf[(x, y)].symbol() == "┃").collect()
    }

    fn many_tasks(app: &mut super::TuiApp, n: u32) {
        use super::super::state::TuiSnapshot;
        use super::test_support::task;
        use estado_core::domain::TaskStatus;
        let mut snap: TuiSnapshot = app.snapshot.clone().expect("snapshot");
        for i in 0..n {
            snap.tasks.push(task(
                200 + i,
                None,
                TaskStatus::Defined,
                2,
                &format!("Extra {i}"),
            ));
        }
        app.apply_snapshot(snap);
    }

    #[test]
    fn long_lists_get_a_border_scrollbar_and_an_idx_total_counter() {
        let mut app = app();
        app.active_view = ActiveView::Board;
        // Five tasks fit: no thumb, but the counter still says where the cursor is.
        let buf = draw(&mut app, 150, 40);
        let wall = |buf: &Buffer, y: u16| {
            row_text(buf, y)
                .chars()
                .position(|c| c == '┬')
                .expect("shared wall") as u16
        };
        let (_, y) = find(&buf, "─ Board ").expect("board title");
        let right = wall(&buf, y);
        let bottom = buf.area.height - 2;
        assert!(thumb_rows(&buf, right, y + 1, bottom).is_empty());
        assert!(
            row_text(&buf, bottom).contains(" 1/4 "),
            "counter:\n{}",
            screen(&buf)
        );

        many_tasks(&mut app, 40);
        let buf = draw(&mut app, 150, 30);
        let (_, y) = find(&buf, "─ Board ").expect("board title");
        let right = wall(&buf, y);
        let bottom = buf.area.height - 2;
        let top_thumb = thumb_rows(&buf, right, y + 1, bottom);
        assert!(
            !top_thumb.is_empty(),
            "thumb on the wall:\n{}",
            screen(&buf)
        );
        assert_eq!(top_thumb[0], y + 1, "starts at the top");
        assert!(
            row_text(&buf, bottom).contains(" 1/44 "),
            "{}",
            screen(&buf)
        );

        // Jump to the end: the counter and the thumb follow.
        app.board_state.select(Some(app.board_rows().len() - 1));
        let buf = draw(&mut app, 150, 30);
        let thumb = thumb_rows(&buf, right, y + 1, bottom);
        assert_eq!(
            thumb.last().copied(),
            Some(bottom - 1),
            "thumb at the bottom:\n{}",
            screen(&buf)
        );
        assert!(row_text(&buf, bottom).contains(" 44/44 "));

        // Other lists carry the counter too.
        app.active_view = ActiveView::Decisions;
        let buf = draw(&mut app, 150, 30);
        assert!(row_text(&buf, bottom).contains(" 1/1 "), "{}", screen(&buf));

        // Stacked over its detail pane, a list's bottom border is the detail's titled top: the
        // counter moves up beside the other metadata.
        for (view, title, needle) in [
            (ActiveView::Board, "─ Board ", " 44/44 · "),
            (ActiveView::Decisions, "─ Decisions ", " 1/1 · "),
            (ActiveView::Inbox, "─ Open Questions ", " 1/1 · "),
        ] {
            app.active_view = view;
            let buf = draw(&mut app, 84, 30);
            let (_, y) = find(&buf, title).unwrap_or_else(|| panic!("{title}"));
            assert!(
                row_text(&buf, y).contains(needle),
                "{view:?}:\n{}",
                screen(&buf)
            );
        }
    }

    #[test]
    fn overflowing_inspector_and_chat_panes_get_a_scrollbar() {
        let mut app = app();
        app.active_view = ActiveView::Rooms;
        let buf = draw(&mut app, 150, 40);
        let right = buf.area.width - 1;
        assert!(
            thumb_rows(&buf, right, 2, buf.area.height - 2).is_empty(),
            "two messages fit"
        );
        app.active_thread_messages = (1..=40)
            .map(|i| message(i, super::test_support::HUMAN, &format!("line {i}")))
            .collect();
        let buf = draw(&mut app, 150, 30);
        let thumb = thumb_rows(&buf, right, 2, buf.area.height - 2);
        assert!(!thumb.is_empty(), "chat thumb:\n{}", screen(&buf));
        assert!(
            thumb.last().copied() >= Some(buf.area.height - 8),
            "bottom-anchored chat starts at the newest: {thumb:?}"
        );

        app.active_view = ActiveView::Board;
        app.focus = super::super::state::FocusZone::MainSecondary;
        let buf = draw(&mut app, 150, 16);
        assert!(
            !thumb_rows(&buf, right, 2, buf.area.height - 2).is_empty(),
            "details thumb:\n{}",
            screen(&buf)
        );
    }

    #[test]
    fn scrolled_up_chat_shows_a_newer_pill_that_jumps_down() {
        let mut app = app();
        app.active_view = ActiveView::Rooms;
        app.active_thread_messages = (1..=30)
            .map(|i| message(i, super::test_support::HUMAN, &format!("line {i}")))
            .collect();
        let s = screen(&draw(&mut app, 150, 30));
        assert!(!s.contains("newer"), "at the bottom: no pill");
        app.inspector_scroll = 6;
        let s = screen(&draw(&mut app, 150, 30));
        assert!(!s.contains("newer"), "scrolled up, nothing new yet");
        assert!(s.contains("line 26"), "{s}");

        app.active_thread_messages
            .push(message(31, super::test_support::AGENT_A, "fresh news"));
        app.active_thread_messages
            .push(message(32, super::test_support::AGENT_A, "more news"));
        let buf = draw(&mut app, 150, 30);
        let s = screen(&buf);
        assert!(s.contains("↓ 2 newer"), "pill:\n{s}");
        assert!(s.contains("line 26"), "reading position kept:\n{s}");
        assert!(!s.contains("fresh news"));
        let (x, y) = find(&buf, "↓ 2 newer").expect("pill");
        assert_eq!(app.hit_test(x + 1, y), Some(ClickTarget::JumpToNewest));

        app.inspector_scroll = 0;
        let s = screen(&draw(&mut app, 150, 30));
        assert!(!s.contains("newer"), "gone at the bottom:\n{s}");
        assert!(s.contains("more news"));
    }

    #[test]
    fn mention_popup_sits_above_the_reply_box_and_is_clickable() {
        let mut app = app();
        app.active_view = ActiveView::Rooms;
        focused_reply(&mut app, "ping @ma", false);
        let buf = draw(&mut app, 150, 40);
        let s = screen(&buf);
        let (_, reply_y) = find(&buf, "Reply to").expect("reply box");
        let (x, y) = find(&buf, "@mention").expect("popup title");
        assert_eq!(y + 5, reply_y, "right above the reply box:\n{s}");
        assert!(row_text(&buf, y + 1).contains("│ @maya "), "{s}");
        assert!(row_text(&buf, y + 2).contains("│ @maya/agy-owl"), "{s}");
        assert!(row_text(&buf, y + 3).contains("│ @maya/claude-owl"), "{s}");
        assert_eq!(
            app.hit_test(x, y + 2),
            Some(ClickTarget::MentionCandidate(1))
        );
        assert!(s.contains("Tab/Enter complete"), "footer hint:\n{s}");
    }

    #[test]
    fn chat_and_inspector_bodies_render_lightweight_markdown() {
        let mut app = app();
        app.active_view = ActiveView::Rooms;
        let body =
            "**Ship** it:\n- one\n- `two`\n```\nlet x = **y**;\n```\nsee [docs](https://e.io)";
        app.active_thread_messages = vec![message(1, super::test_support::HUMAN, body)];
        let s = screen(&draw(&mut app, 150, 40));
        for needle in [
            "Ship it:",
            "• one",
            "• two",
            "│ let x = **y**;",
            "see docs (https://e.io)",
        ] {
            assert!(s.contains(needle), "missing {needle:?}:\n{s}");
        }
        assert!(!s.contains("**Ship**") && !s.contains("```"), "{s}");

        // Many markdown messages in a short pane still clamp exactly to the oldest line.
        app.active_thread_messages = (1..=12)
            .map(|i| {
                message(
                    i,
                    super::test_support::HUMAN,
                    &format!("# Note {i}\n{body}"),
                )
            })
            .collect();
        app.inspector_scroll = u16::MAX;
        let s = screen(&draw(&mut app, 150, 24));
        assert!(s.contains("Note 1"), "oldest message reachable:\n{s}");

        // Inspector body: the task description.
        let mut snap = app.snapshot.clone().expect("snapshot");
        snap.tasks[0].description = "## Goal\nKeep *calm* and `ship`".into();
        app.apply_snapshot(snap);
        app.active_view = ActiveView::Board;
        let s = screen(&draw(&mut app, 150, 40));
        assert!(
            s.contains("Goal") && s.contains("Keep calm and ship"),
            "{s}"
        );
        assert!(!s.contains("## Goal") && !s.contains("*calm*"), "{s}");
    }

    #[test]
    fn loading_sending_and_reconnecting_states_spin_with_the_clock() {
        use super::super::charts::spinner;
        use super::super::state::{PendingSend, SendOrigin, SseStatus, TuiApp};
        assert_eq!(spinner(0), "⠋");
        assert_eq!(spinner(80), "⠙");
        assert_eq!(spinner(800), "⠋", "ten frames loop");
        let frame = spinner(NOW);
        let next = spinner(NOW + 80);
        assert_ne!(frame, next);

        let mut loading = TuiApp::new(false);
        loading.now_ms_override = Some(NOW);
        let s = screen(&draw(&mut loading, 100, 30));
        assert!(s.contains(&format!("{frame} Connecting to")), "{s}");
        loading.now_ms_override = Some(NOW + 80);
        let s = screen(&draw(&mut loading, 100, 30));
        assert!(
            s.contains(&format!("{next} Connecting to")),
            "next frame:\n{s}"
        );

        let mut app = app();
        app.sse_status = SseStatus::Reconnecting("refused".into());
        let s = screen(&draw(&mut app, 150, 40));
        assert!(s.contains(&format!("{frame} reconnecting")), "header:\n{s}");

        app.active_view = ActiveView::Rooms;
        app.active_thread_id = None;
        let s = screen(&draw(&mut app, 150, 40));
        assert!(s.contains(&format!("{frame} Loading messages…")), "{s}");

        app.active_thread_id = Some("thr_planning".into());
        focused_reply(&mut app, "on its way", false);
        app.pending_sends.push(PendingSend {
            action_id: 7,
            origin: SendOrigin::Reply {
                draft_key: "thread:thr_planning".into(),
            },
            awaiting_step_up: false,
        });
        let s = screen(&draw(&mut app, 150, 40));
        assert!(s.contains(&format!("{frame} Sending…")), "reply box:\n{s}");
    }

    #[test]
    fn toasts_overlay_the_status_line_without_moving_any_pane() {
        let mut app = app();
        app.active_view = ActiveView::Board;
        let top = |app: &mut super::TuiApp| {
            let buf = draw(app, 150, 40);
            let (_, y) = find(&buf, "─ Board ").expect("board title");
            (y, buf)
        };
        let (quiet_y, quiet) = top(&mut app);
        let footer = quiet.area.height - 1;
        assert!(row_text(&quiet, footer).contains("j/k select"));

        app.set_status("Task 138 started");
        let (y, buf) = top(&mut app);
        assert_eq!(y, quiet_y, "a status toast doesn't push the panes down");
        let status_line = row_text(&buf, footer);
        assert!(status_line.contains("✓ Task 138 started"), "{status_line}");
        assert!(status_line.contains("j/k select"), "hints still follow it");

        app.last_error = Some("connection refused".into());
        let (y, buf) = top(&mut app);
        assert_eq!(y, quiet_y, "nor does an error");
        assert!(row_text(&buf, footer).contains("⚠ connection refused"));

        app.last_error = Some("x".repeat(400));
        let (y, buf) = top(&mut app);
        assert_eq!(y, quiet_y);
        assert!(row_text(&buf, footer).contains('…'), "long errors are cut");

        app.last_error = None;
        app.status_banner = None;
        app.apply_snapshot(snapshot(true));
        let (y, buf) = top(&mut app);
        assert_eq!(y, quiet_y, "nor does the pause notice");
        assert!(row_text(&buf, footer).contains("Project paused"));
    }

    #[test]
    fn artifacts_view_renders_markdown_sidebar_badge_and_board_strip() {
        let mut app = app();
        // Board inspector shows linked artifact chips on task #138.
        app.active_view = ActiveView::Board;
        let board_s = screen(&draw(&mut app, 150, 42));
        assert!(board_s.contains("ARTIFACTS"), "{board_s}");
        assert!(board_s.contains("A1 [plan · in_review]"), "{board_s}");
        assert!(board_s.contains("8 Artifacts"), "{board_s}");

        // View 8 renders the Artifacts list, Markdown reader, and footer actions.
        app.active_view = ActiveView::Artifacts;
        let art_s = screen(&draw(&mut app, 150, 42));
        assert!(art_s.contains("Artifacts"), "{art_s}");
        assert!(art_s.contains("A1"), "{art_s}");
        assert!(art_s.contains("Artifacts Rollout Plan"), "{art_s}");
        assert!(art_s.contains("Phase 1: Core & CLI"), "{art_s}");
        assert!(art_s.contains("y approve"), "{art_s}");
        assert!(art_s.contains("f kind"), "{art_s}");
    }
}
