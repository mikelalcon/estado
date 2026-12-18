//! Modal overlays & mouse hit-test regions (`#139`).
//!
//! Renders centered popups over the active view when `app.overlay != OverlayState::None`:
//! - `QuickJump` (`Ctrl+K` / `/`): search input, live FTS5 loading indicator, scrollable results
//!   with color-coded kind pills (`view`, `project`, `task`, `question`, `decision`, `message`).
//! - `Help` (`?`): 2-column keybinding cheat sheet (navigation, actions, mouse, views).
//! - `ServerSwitcher` (`S`): configured servers with URL, owner, default star, RAM human handle.
//! - `Composer`: room/entity replies, answers, new task (P0..P3 chips), stall & pause reasons.
//! - `HumanStepUp`: RFC 8628 device code + verification URL for the RAM-only `est_u_` session.
//!
//! Overlays are modal: while one is open, every background click region registered by
//! `views::render` is dropped so clicks can never leak through to the view underneath. Read-only
//! pickers (Help, Quick Jump, Server Switcher) also register the backdrop around the popup as
//! `ClickTarget::CloseOverlay`; the Composer and Step-Up modals only close via `Esc` so a stray
//! click cannot discard typed text or cancel an in-flight browser approval.

use super::state::{
    BorderScrollbar, ClickTarget, ComposerKind, OverlayState, QuickJumpEntry, TuiApp,
};
use super::text_input::TextInput;
use super::{charts, theme, views};
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap,
};

/// Render the active overlay (if any) above the current view.
pub fn render_overlays(frame: &mut Frame<'_>, app: &mut TuiApp) {
    if matches!(app.overlay, OverlayState::None) {
        return;
    }
    let area = frame.area();
    // Modal: background regions must not receive clicks while a popup is open, and the view's
    // text cursor is covered; a modal with its own input sets the cursor again (#158).
    app.click_regions.clear();
    app.text_cursor = None;
    dim_backdrop(frame, area);

    match app.overlay.clone() {
        OverlayState::None => {}
        OverlayState::Help => render_help(frame, app, area),
        OverlayState::QuickJump {
            query,
            results,
            selected,
            loading,
        } => render_quick_jump(frame, app, area, &query, &results, selected, loading),
        OverlayState::ServerSwitcher { selected } => {
            render_server_switcher(frame, app, area, selected);
        }
        OverlayState::Composer {
            kind,
            input,
            priority,
            hint,
            pending,
            error,
        } => {
            // While sending, the spinner frame to show (#161).
            let sending = pending.map(|_| charts::spinner(app.now_ms()));
            app.text_cursor = render_composer(
                frame,
                area,
                &kind,
                &input,
                priority,
                &hint,
                sending,
                error.as_deref(),
            );
        }
        OverlayState::ConfirmAcceptPick {
            code,
            title,
            pick,
            sure,
            ..
        } => render_confirm_accept_pick(frame, app, area, &code, &title, &pick, sure),
        OverlayState::HumanStepUp {
            action_hint,
            user_code,
            verification_uri,
            error,
        } => render_step_up(
            frame,
            area,
            &action_hint,
            &user_code,
            &verification_uri,
            error.as_deref(),
            charts::spinner(app.now_ms()),
        ),
    }
}

// ---------------------------------------------------------------------------
// Geometry & backdrop
// ---------------------------------------------------------------------------

/// Centered popup of at most `width` x `height`, clamped to fit inside `area` with a margin.
pub fn popup_rect(area: Rect, width: u16, height: u16) -> Rect {
    let w = width
        .min(area.width.saturating_sub(4))
        .max(area.width.min(20));
    let h = height
        .min(area.height.saturating_sub(2))
        .max(area.height.min(5));
    Rect::new(
        area.x + (area.width.saturating_sub(w)) / 2,
        area.y + (area.height.saturating_sub(h)) / 2,
        w,
        h,
    )
}

fn dim_backdrop(frame: &mut Frame<'_>, area: Rect) {
    frame.buffer_mut().set_style(
        area,
        theme::muted()
            .bg(Color::Reset)
            .remove_modifier(Modifier::BOLD),
    );
}

/// Register the four strips around `popup` as `CloseOverlay` (clicks inside the popup that miss
/// a row do nothing).
fn register_backdrop(app: &mut TuiApp, area: Rect, popup: Rect) {
    let right = area.x + area.width;
    let bottom = area.y + area.height;
    let popup_right = popup.x + popup.width;
    let popup_bottom = popup.y + popup.height;
    let strips = [
        Rect::new(area.x, area.y, area.width, popup.y.saturating_sub(area.y)),
        Rect::new(
            area.x,
            popup_bottom,
            area.width,
            bottom.saturating_sub(popup_bottom),
        ),
        Rect::new(
            area.x,
            popup.y,
            popup.x.saturating_sub(area.x),
            popup.height,
        ),
        Rect::new(
            popup_right,
            popup.y,
            right.saturating_sub(popup_right),
            popup.height,
        ),
    ];
    for r in strips {
        app.register_click(r, ClickTarget::CloseOverlay);
    }
}

fn modal_block(title: String, color: Color) -> Block<'static> {
    theme::callout(title, color)
}

fn key_span(key: &str) -> Span<'static> {
    Span::styled(
        key.to_string(),
        Style::default()
            .fg(Color::Yellow)
            .add_modifier(Modifier::BOLD),
    )
}

fn footer_line(items: &[(&str, &str)]) -> Line<'static> {
    let mut spans = Vec::new();
    for (i, (k, label)) in items.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" · ", theme::muted()));
        }
        spans.push(key_span(k));
        spans.push(Span::styled(format!(" {label}"), theme::secondary()));
    }
    Line::from(spans)
}

/// Scrollbar thumb on `popup`'s right border beside `inner`'s rows, when `total` rows overflow
/// them (#161).
fn popup_scrollbar(frame: &mut Frame<'_>, popup: Rect, inner: Rect, total: usize, offset: usize) {
    views::draw_border_scrollbar(
        frame,
        BorderScrollbar {
            track: Rect::new(popup.right().saturating_sub(1), inner.y, 1, inner.height),
            total,
            viewport: usize::from(inner.height),
            offset,
            focused: true,
        },
    );
}

fn row(inner: Rect, offset: u16) -> Rect {
    Rect::new(inner.x, inner.y + offset, inner.width, 1)
}

fn truncate(s: &str, max: usize) -> String {
    if max == 0 {
        return String::new();
    }
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

// ---------------------------------------------------------------------------
// Quick Jump
// ---------------------------------------------------------------------------

fn kind_pill_color(kind: &str) -> Color {
    match kind {
        "view" => Color::Blue,
        "project" => Color::Green,
        "task" => Color::Cyan,
        "question" => Color::Yellow,
        "decision" => Color::Magenta,
        "message" => Color::LightGreen,
        "epic" | "milestone" => Color::LightMagenta,
        _ => Color::Gray,
    }
}

fn quick_jump_row(entry: &QuickJumpEntry, width: usize) -> Line<'static> {
    let pill = format!(" {:<8} ", truncate(&entry.kind, 8));
    let label_w = width.saturating_sub(pill.chars().count() + 1).max(8);
    let label = truncate(&entry.label, label_w);
    let detail_w = label_w.saturating_sub(label.chars().count() + 2);
    let mut spans = vec![
        Span::styled(pill, theme::badge(kind_pill_color(&entry.kind))),
        Span::raw(" "),
        Span::styled(label, theme::text().add_modifier(Modifier::BOLD)),
    ];
    let detail = entry
        .detail
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if !detail.is_empty() && detail_w > 3 {
        spans.push(Span::styled(
            format!("  {}", truncate(&detail, detail_w)),
            theme::muted(),
        ));
    }
    Line::from(spans)
}

fn render_quick_jump(
    frame: &mut Frame<'_>,
    app: &mut TuiApp,
    area: Rect,
    query: &TextInput,
    results: &[QuickJumpEntry],
    selected: usize,
    loading: bool,
) {
    let popup = popup_rect(area, 96, 24);
    frame.render_widget(Clear, popup);
    register_backdrop(app, area, popup);

    let status = if loading {
        Span::styled(
            format!(" {} searching… ", charts::spinner(app.now_ms())),
            Style::default().fg(Color::Yellow),
        )
    } else {
        Span::styled(format!(" {} results ", results.len()), theme::muted())
    };
    let block = modal_block(" Quick Jump ".into(), Color::Cyan)
        .title(Line::from(status).alignment(Alignment::Right))
        .title_bottom(footer_line(&[
            ("↑/↓", "select"),
            ("Enter", "jump"),
            ("Esc", "close"),
        ]));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.height < 3 {
        return;
    }

    // Search input: one row scrolled around the cursor.
    let prefix = " › ";
    let prefix_w = prefix.chars().count() as u16;
    let view = query.single_line_view(inner.width.saturating_sub(prefix_w).max(1));
    let mut input = vec![Span::styled(
        prefix,
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    )];
    if query.is_empty() {
        input.push(Span::styled(
            "Search tasks, Q#, D#, messages, projects, views…",
            theme::muted(),
        ));
    } else {
        input.push(Span::styled(
            view.text,
            theme::text().add_modifier(Modifier::BOLD),
        ));
    }
    frame.render_widget(Paragraph::new(Line::from(input)), row(inner, 0));
    app.text_cursor = Some((
        (inner.x + prefix_w + view.cursor_col).min(inner.x + inner.width.saturating_sub(1)),
        inner.y,
    ));
    let query = query.as_str();
    frame.render_widget(
        Paragraph::new(Span::styled(
            "─".repeat(inner.width as usize),
            theme::muted(),
        )),
        row(inner, 1),
    );

    let list_area = Rect::new(inner.x, inner.y + 2, inner.width, inner.height - 2);
    if results.is_empty() {
        let msg = if loading {
            "  Searching the server index…".to_string()
        } else if query.trim().is_empty() {
            "  Type to search.".to_string()
        } else {
            format!("  No matches for \"{}\".", query.trim())
        };
        frame.render_widget(Paragraph::new(Span::styled(msg, theme::muted())), list_area);
        return;
    }
    let width = list_area.width.saturating_sub(2) as usize;
    let items: Vec<ListItem<'static>> = results
        .iter()
        .map(|e| ListItem::new(quick_jump_row(e, width)))
        .collect();
    let mut state = ListState::default();
    state.select(Some(selected.min(results.len() - 1)));
    frame.render_stateful_widget(
        List::new(items)
            .highlight_style(theme::selection(true))
            .highlight_symbol("▸ "),
        list_area,
        &mut state,
    );
    let offset = state.offset();
    for r in 0..list_area.height {
        let idx = offset + r as usize;
        if idx >= results.len() {
            break;
        }
        app.register_click(row(list_area, r), ClickTarget::QuickJumpRow(idx));
    }
    popup_scrollbar(frame, popup, list_area, results.len(), offset);
}

// ---------------------------------------------------------------------------
// Help
// ---------------------------------------------------------------------------

type HelpSection = (&'static str, &'static [(&'static str, &'static str)]);

const HELP_LEFT: &[HelpSection] = &[
    (
        "NAVIGATION",
        &[
            ("1-7", "switch view"),
            ("← → h l", "move one column (pane)"),
            ("Enter", "open: details / room / thread"),
            ("Esc", "back one column"),
            ("j/k ↑/↓", "move in the focused pane"),
            ("g / G", "first / last (start / end)"),
            ("PgUp/PgDn", "scroll details or chat by page"),
            ("Tab", "next inspector tab / inbox category /"),
            ("", "Rooms column / view"),
            ("Shift+Tab", "the same, backwards"),
            ("[ / ]", "focus projects / back to view"),
            ("b", "sidebar (auto-hides below 116 cols)"),
            ("T", "next colour theme (remembered)"),
            ("S", "switch server"),
            ("Ctrl+K  /", "quick jump"),
            ("A", "toggle all / open items"),
            ("r", "refresh now"),
            ("q  Ctrl+C", "quit"),
        ],
    ),
    (
        "VIEWS",
        &[
            ("1", "Overview · milestones, epics, ETA"),
            ("2", "Board · tasks + inspector"),
            ("3", "Needs You · questions & inbox"),
            ("4", "Rooms · threads & chat"),
            ("5", "Decisions"),
            ("6", "Timeline"),
            ("7", "Party · agents & quotas"),
        ],
    ),
    (
        "TEXT FIELDS",
        &[
            ("Ctrl+A/E", "line start / end (Home/End)"),
            ("Alt+←/→", "word left / right (Alt+b/f)"),
            ("Ctrl+W/U/K", "delete word / to start / to end"),
            ("Alt+Enter", "new line (Ctrl+J) → multiline"),
            ("Ctrl+O", "reply box 1-line ⇄ multiline"),
            ("Ctrl+S", "send (multiline: Enter = line)"),
            ("@name", "mention list: ↑/↓, Tab/Enter, Esc"),
            ("paste", "inserted as text, never sends"),
        ],
    ),
];

const HELP_RIGHT: &[HelpSection] = &[
    (
        "ACTIONS",
        &[
            ("c", "focus docked reply bar (Enter sends)"),
            ("n", "new task (Tab cycles P0..P3)"),
            ("s", "start task (Board)"),
            ("d", "mark task done (Board)"),
            ("x", "stall task with reason (Board)"),
            ("a", "answer question (Needs You)"),
            ("y", "accept pick / acknowledge item"),
            ("P", "pause / unpause project"),
            ("L", "human login (RAM-only)"),
            ("Y", "copy selection (OSC 52 clipboard)"),
            ("M", "mouse on/off (off: select text)"),
        ],
    ),
    (
        "ROOMS",
        &[
            ("← →", "Rooms · Threads · Messages"),
            ("↑ ↓", "change room / thread, scroll chat"),
            ("Enter", "open room → thread → reply box"),
            ("Esc", "back one column (reply box first)"),
            ("n", "new thread in the selected room"),
            ("N", "new room"),
            ("c", "reply to the open thread"),
            ("G", "jump to the ↓ newer messages"),
        ],
    ),
    (
        "MOUSE",
        &[
            ("click", "tabs, rows, reply bar, [1-line]/[Multiline]"),
            ("wheel", "scrolls the pane or popup under it"),
            ("outside", "click outside a picker to close it"),
        ],
    ),
    (
        "HUMAN STEP-UP",
        &[
            ("a/y P", "answers and pause need a human session:"),
            ("", "approve once in the browser; the token"),
            ("", "stays in RAM and is never written to disk"),
        ],
    ),
];

fn help_lines(sections: &[HelpSection], key_w: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for (i, (title, rows)) in sections.iter().enumerate() {
        if i > 0 {
            lines.push(Line::from(""));
        }
        lines.push(Line::from(Span::styled(
            (*title).to_string(),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        )));
        for (key, desc) in *rows {
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  {key:<key_w$}"),
                    Style::default()
                        .fg(Color::Yellow)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled((*desc).to_string(), theme::secondary()),
            ]));
        }
    }
    lines
}

/// Keyboard & mouse cheat sheet (#139). Two columns when wide; scrolls with ↑/↓, PgUp/PgDn and
/// the wheel when taller than the terminal, with a scrollbar on its border (#161).
fn render_help(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect) {
    let left = help_lines(HELP_LEFT, 11);
    let right = help_lines(HELP_RIGHT, 8);
    let two_col = area.width >= 90;
    let content_h = if two_col {
        left.len().max(right.len())
    } else {
        left.len() + right.len() + 1
    };
    // 112 wide: both columns' longest lines fit without clipping.
    let popup = popup_rect(area, 112, u16::try_from(content_h + 2).unwrap_or(u16::MAX));
    frame.render_widget(Clear, popup);
    // Help is read-only: any click (inside or outside) closes it.
    app.register_click(area, ClickTarget::CloseOverlay);

    let rows = usize::from(popup.height.saturating_sub(2));
    let max_scroll = u16::try_from(content_h.saturating_sub(rows)).unwrap_or(u16::MAX);
    app.overlay_scroll = app.overlay_scroll.min(max_scroll);
    let scroll = app.overlay_scroll;
    let mut footer = Vec::new();
    if max_scroll > 0 {
        footer.push(("↑/↓ PgUp/PgDn", "scroll"));
    }
    footer.push(("Esc / ? / Enter", "close"));
    let block = modal_block(" Keyboard & Mouse Help ".into(), Color::Cyan)
        .title_bottom(footer_line(&footer));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if two_col {
        let half = inner.width / 2;
        let l = Rect::new(inner.x + 1, inner.y, half.saturating_sub(1), inner.height);
        let r = Rect::new(
            inner.x + half + 1,
            inner.y,
            inner.width - half - 1,
            inner.height,
        );
        frame.render_widget(Paragraph::new(left).scroll((scroll, 0)), l);
        frame.render_widget(Paragraph::new(right).scroll((scroll, 0)), r);
    } else {
        // One row per line (no wrapping) so the scroll range is exact.
        let mut all = left;
        all.push(Line::from(""));
        all.extend(right);
        frame.render_widget(
            Paragraph::new(all).scroll((scroll, 0)),
            Rect::new(
                inner.x + 1,
                inner.y,
                inner.width.saturating_sub(1),
                inner.height,
            ),
        );
    }
    popup_scrollbar(frame, popup, inner, content_h, usize::from(scroll));
}

// ---------------------------------------------------------------------------
// Server Switcher
// ---------------------------------------------------------------------------

fn render_server_switcher(frame: &mut Frame<'_>, app: &mut TuiApp, area: Rect, selected: usize) {
    let height = u16::try_from(app.servers.len().max(1) + 4).unwrap_or(u16::MAX);
    let popup = popup_rect(area, 96, height);
    frame.render_widget(Clear, popup);
    register_backdrop(app, area, popup);

    let block = modal_block(" Switch Server ".into(), Color::Blue).title_bottom(footer_line(&[
        ("↑/↓", "select"),
        ("Enter", "switch"),
        ("Esc", "cancel"),
    ]));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if app.servers.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled("  No servers configured.", theme::muted())),
                Line::from(Span::styled(
                    "  Run `estado login [server-url]` to connect this machine.",
                    theme::muted(),
                )),
            ]),
            inner,
        );
        return;
    }

    let active = app.active_server_idx;
    let rows: Vec<Line<'static>> = app
        .servers
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let is_sel = i == selected;
            let base = if is_sel {
                theme::selection(true)
            } else {
                theme::text()
            };
            // On the selection bar every span keeps the bar colours (no cyan-on-cyan).
            let tint = |c: Color| if is_sel { base } else { base.fg(c) };
            let mut spans = vec![
                Span::styled(if is_sel { "▸ " } else { "  " }, tint(Color::Cyan)),
                Span::styled(if i == active { "● " } else { "  " }, tint(Color::Green)),
                Span::styled(
                    format!("{:<14}", truncate(&s.name, 14)),
                    base.add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(" {:<36}", truncate(&s.server_url, 36)),
                    tint(theme::palette().text),
                ),
                Span::styled(
                    format!(" @{}", s.owner_handle.trim_start_matches('@')),
                    tint(Color::Cyan),
                ),
            ];
            if s.is_default {
                spans.push(Span::styled(" ★ default", tint(Color::Yellow)));
            }
            if let Some(h) = &s.human_handle {
                spans.push(Span::styled(
                    format!("  👤 @{h} (RAM)"),
                    tint(Color::Green).add_modifier(Modifier::BOLD),
                ));
            }
            Line::from(spans)
        })
        .collect();
    // Scrolled so the selected server stays in view (#161).
    let visible = usize::from(inner.height);
    let offset = (selected + 1).saturating_sub(visible);
    let total = rows.len();
    for (off, (i, line)) in rows.into_iter().enumerate().skip(offset).enumerate() {
        let Ok(off) = u16::try_from(off) else {
            break;
        };
        if off >= inner.height {
            break;
        }
        let r = row(inner, off);
        frame.render_widget(Paragraph::new(line), r);
        app.register_click(r, ClickTarget::SelectServer(i));
    }
    popup_scrollbar(frame, popup, inner, total, offset);
}

// ---------------------------------------------------------------------------
// Composer
// ---------------------------------------------------------------------------

fn composer_input_label(kind: &ComposerKind) -> &'static str {
    match kind {
        ComposerKind::RoomReply { .. } | ComposerKind::EntityReply { .. } => " Message ",
        ComposerKind::AnswerQuestion { .. } => " Answer ",
        ComposerKind::NewTask | ComposerKind::NewThread { .. } => " Title ",
        ComposerKind::NewRoom => " Name ",
        ComposerKind::StallTask { .. } | ComposerKind::PauseProject => " Reason ",
    }
}

fn needs_step_up(kind: &ComposerKind) -> bool {
    matches!(
        kind,
        ComposerKind::AnswerQuestion { .. } | ComposerKind::PauseProject
    )
}

/// Draw the composer modal; returns where the terminal cursor goes (none while sending).
/// `spinning` is the spinner frame while the submit is in flight.
#[allow(clippy::too_many_arguments)]
fn render_composer(
    frame: &mut Frame<'_>,
    area: Rect,
    kind: &ComposerKind,
    input: &TextInput,
    priority: u8,
    hint: &str,
    spinning: Option<&str>,
    error: Option<&str>,
) -> Option<(u16, u16)> {
    let sending = spinning.is_some();
    let popup = popup_rect(area, 84, 14);
    frame.render_widget(Clear, popup);

    let send_label = match kind {
        ComposerKind::PauseProject => "pause",
        ComposerKind::NewTask | ComposerKind::NewThread { .. } | ComposerKind::NewRoom => "create",
        ComposerKind::AnswerQuestion { .. } => "answer",
        ComposerKind::StallTask { .. } => "stall",
        _ => "send",
    };
    let mut footer = if sending {
        vec![("Esc", "hide (keeps sending)")]
    } else {
        vec![("Enter", send_label), ("Esc", "cancel")]
    };
    if !sending && kind.allows_newlines() {
        footer.push(("Alt+Enter", "new line"));
    }
    if !sending && matches!(kind, ComposerKind::NewTask) {
        footer.push(("Tab", "priority"));
    }
    let color = if matches!(kind, ComposerKind::PauseProject) {
        Color::LightRed
    } else {
        Color::Yellow
    };
    let title = if let Some(spin) = spinning {
        format!(" {} · {spin} Sending… ", kind.title())
    } else {
        format!(" {} ", kind.title())
    };
    let block = modal_block(title, color).title_bottom(footer_line(&footer));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.height < 4 {
        return None;
    }

    let mut y = 0u16;
    // Context lines: last error, question title, hint.
    let mut ctx: Vec<Line<'static>> = Vec::new();
    if let Some(err) = error {
        ctx.push(Line::from(Span::styled(
            truncate(&format!("⚠ {err}"), usize::from(inner.width)),
            Style::default()
                .fg(theme::palette().danger)
                .add_modifier(Modifier::BOLD),
        )));
    }
    if let ComposerKind::AnswerQuestion { title, .. } = kind {
        ctx.push(Line::from(Span::styled(
            title.clone(),
            theme::text().add_modifier(Modifier::BOLD),
        )));
    }
    if !hint.trim().is_empty() && !matches!(kind, ComposerKind::NewTask) {
        ctx.push(Line::from(Span::styled(
            hint.to_string(),
            Style::default().fg(Color::Cyan),
        )));
    }
    for line in ctx {
        if y + 3 >= inner.height {
            break;
        }
        frame.render_widget(Paragraph::new(line), row(inner, y));
        y += 1;
    }

    // Priority chips for New Task
    if matches!(kind, ComposerKind::NewTask) && y + 3 < inner.height {
        let mut spans = vec![Span::styled("Priority ", theme::secondary())];
        for p in 0..4u8 {
            let style = if p == priority {
                theme::priority_chip(p)
            } else {
                theme::muted()
            };
            spans.push(Span::styled(format!(" P{p} "), style));
            spans.push(Span::raw(" "));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), row(inner, y));
        y += 1;
    }

    // Step-up notice
    let notice_h = u16::from(needs_step_up(kind));
    let box_h = inner.height.saturating_sub(y + notice_h).max(3);
    let box_area = Rect::new(
        inner.x,
        inner.y + y,
        inner.width,
        box_h.min(inner.height - y),
    );
    let label = if sending {
        " Sending… "
    } else {
        composer_input_label(kind)
    };
    let input_block = Block::default()
        .title(Span::styled(label, theme::secondary()))
        .borders(Borders::TOP)
        .border_type(BorderType::Rounded)
        .border_style(theme::muted());
    let input_inner = input_block.inner(box_area);
    frame.render_widget(input_block, box_area);

    let mut caret = None;
    if input_inner.width > 0 && input_inner.height > 0 {
        if input.is_empty() {
            frame.render_widget(
                Paragraph::new(Span::styled(kind.placeholder().to_string(), theme::muted()))
                    .wrap(Wrap { trim: false }),
                input_inner,
            );
            caret = Some((input_inner.x, input_inner.y));
        } else {
            // Wrapped rows, scrolled so the cursor's row stays in view.
            let view = input.wrapped_view(input_inner.width);
            let scroll = (view.cursor_row + 1).saturating_sub(usize::from(input_inner.height));
            let style = if sending {
                theme::secondary()
            } else {
                theme::text()
            };
            let lines: Vec<Line<'static>> = view
                .rows
                .into_iter()
                .skip(scroll)
                .map(|r| Line::from(Span::styled(r, style)))
                .collect();
            frame.render_widget(Paragraph::new(lines), input_inner);
            let cursor_row = u16::try_from(view.cursor_row - scroll).unwrap_or(0);
            caret = Some((input_inner.x + view.cursor_col, input_inner.y + cursor_row));
        }
    }

    if notice_h > 0 {
        let ny = inner.y + inner.height - 1;
        frame.render_widget(
            Paragraph::new(Span::styled(
                "🔒 Needs a human session — you'll approve once in the browser (RAM-only).",
                Style::default().fg(Color::Yellow),
            )),
            Rect::new(inner.x, ny, inner.width, 1),
        );
    }
    if sending { None } else { caret }
}

// ---------------------------------------------------------------------------
// Confirm Accept Pick (#163)
// ---------------------------------------------------------------------------

fn render_confirm_accept_pick(
    frame: &mut Frame<'_>,
    app: &mut TuiApp,
    area: Rect,
    code: &str,
    title: &str,
    pick: &str,
    sure: Option<u8>,
) {
    let popup = popup_rect(area, 82, 13);
    frame.render_widget(Clear, popup);
    register_backdrop(app, area, popup);

    let block = modal_block(
        format!(" Accept Recommended Pick for {code}? "),
        Color::Green,
    )
    .title_bottom(footer_line(&[
        ("Enter", "confirm & answer"),
        ("Esc / n", "cancel"),
    ]));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    if inner.height < 3 {
        return;
    }

    let sure_str = sure.map(|s| format!(" ({s}% sure)")).unwrap_or_default();
    let lines = vec![
        Line::from(vec![
            Span::styled(
                format!("{code} "),
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                title.to_string(),
                theme::text().add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled("Pick: ", theme::muted()),
            Span::styled(
                pick.to_string(),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(sure_str, Style::default().fg(Color::Green)),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "Press Enter to record this answer (only this single question is answered).",
            theme::muted(),
        )),
    ];
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

// ---------------------------------------------------------------------------
// Human Step-Up (RAM-only)
// ---------------------------------------------------------------------------

fn render_step_up(
    frame: &mut Frame<'_>,
    area: Rect,
    action_hint: &str,
    user_code: &str,
    verification_uri: &str,
    error: Option<&str>,
    spin: &str,
) {
    let popup = popup_rect(area, 80, 17);
    frame.render_widget(Clear, popup);
    let color = if error.is_some() {
        Color::LightRed
    } else {
        Color::Yellow
    };
    let block = modal_block(" 🔒 Human Step-Up · RAM-only ".into(), color)
        .title_bottom(footer_line(&[("Esc", "cancel")]));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut lines = vec![
        Line::from(vec![
            Span::styled("Action  ", theme::secondary()),
            Span::styled(
                action_hint.to_string(),
                theme::text().add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(""),
        Line::from(Span::styled(
            "1. Open this URL in your browser (it may have opened already):",
            theme::secondary(),
        )),
        Line::from(Span::styled(
            format!("   {verification_uri}"),
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
        )),
        Line::from(""),
        Line::from(Span::styled(
            "2. Check that the browser shows this code, then approve:",
            theme::secondary(),
        )),
        Line::from(vec![
            Span::raw("   "),
            Span::styled(format!("  {user_code}  "), theme::badge(Color::Yellow)),
        ]),
        Line::from(""),
    ];
    match error {
        Some(err) => {
            lines.push(Line::from(Span::styled(
                format!(
                    "✗ Step-up failed: {}",
                    err.split_whitespace().collect::<Vec<_>>().join(" ")
                ),
                Style::default()
                    .fg(Color::LightRed)
                    .add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(Span::styled(
                "Press Esc to close, then L to try again.",
                theme::muted(),
            )));
        }
        None => lines.push(Line::from(Span::styled(
            format!("{spin} Waiting for approval…"),
            Style::default().fg(Color::Yellow),
        ))),
    }
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "The resulting est_u_ token lives only in this process's memory: it is never \
         written to disk and is discarded when you quit.",
        theme::muted(),
    )));
    frame.render_widget(
        Paragraph::new(lines).wrap(Wrap { trim: false }),
        Rect::new(
            inner.x + 1,
            inner.y,
            inner.width.saturating_sub(2),
            inner.height,
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::super::state::{ActiveView, ClickTarget, ComposerKind, OverlayState};
    use super::super::text_input::TextInput;
    use super::super::views::test_support::{app, draw, find, screen};
    use super::popup_rect;
    use ratatui::layout::Rect;

    fn has_view_regions(app: &super::super::state::TuiApp) -> bool {
        app.click_regions.iter().any(|r| {
            matches!(
                r.target,
                ClickTarget::SelectView(_) | ClickTarget::SelectListRow(_) | ClickTarget::OpenHelp
            )
        })
    }

    #[test]
    fn quick_jump_lists_pills_rows_and_backdrop_closes() {
        let mut app = app();
        app.active_view = ActiveView::Board;
        app.overlay = OverlayState::QuickJump {
            query: "tui".into(),
            results: Vec::new(),
            selected: 0,
            loading: true,
        };
        app.rebuild_quick_jump_results();
        let buf = draw(&mut app, 140, 40);
        let s = screen(&buf);
        assert!(s.contains("Quick Jump"));
        assert!(s.contains("searching…"));
        assert!(s.contains("› tui"));
        assert!(s.contains(" task "), "kind pill:\n{s}");
        assert!(s.contains("#138 Build full 7-view Mission Control TUI"));
        assert!(
            !has_view_regions(&app),
            "background clicks must not leak through"
        );

        let (x, y) = find(&buf, "#138 Build full").expect("first result");
        let Some(ClickTarget::QuickJumpRow(i)) = app.hit_test(x, y) else {
            panic!("result row not clickable");
        };
        let OverlayState::QuickJump { ref results, .. } = app.overlay else {
            unreachable!()
        };
        assert!(results[i].label.contains("#138"));
        assert_eq!(app.hit_test(0, 0), Some(ClickTarget::CloseOverlay));
        // Clicking inside the popup chrome (search box) does nothing.
        let (x, y) = find(&buf, "› tui").expect("search input");
        assert_eq!(app.hit_test(x, y), None);
    }

    #[test]
    fn quick_jump_empty_states() {
        let mut app = app();
        app.overlay = OverlayState::QuickJump {
            query: "zzzz-no-match".into(),
            results: Vec::new(),
            selected: 0,
            loading: false,
        };
        app.rebuild_quick_jump_results();
        let s = screen(&draw(&mut app, 120, 30));
        assert!(s.contains("No matches for \"zzzz-no-match\""));
    }

    #[test]
    fn help_overlay_shows_cheat_sheet_and_any_click_closes() {
        let mut app = app();
        app.overlay = OverlayState::Help;
        let buf = draw(&mut app, 140, 44);
        let s = screen(&buf);
        for needle in [
            "NAVIGATION",
            "VIEWS",
            "ACTIONS",
            "MOUSE",
            "HUMAN STEP-UP",
            "Ctrl+K",
            "pause / unpause",
            // #158 text editing keys; Ctrl+E is no longer the multiline toggle.
            "TEXT FIELDS",
            "Ctrl+A/E",
            "Ctrl+O",
            "never sends",
        ] {
            assert!(s.contains(needle), "help missing {needle}:\n{s}");
        }
        assert!(
            !s.contains("toggle single-line"),
            "stale Ctrl+E toggle:\n{s}"
        );
        let (x, y) = find(&buf, "NAVIGATION").expect("help body");
        assert_eq!(app.hit_test(x, y), Some(ClickTarget::CloseOverlay));
        assert_eq!(app.hit_test(0, 0), Some(ClickTarget::CloseOverlay));
        // Single-column fallback on narrow terminals.
        let s = screen(&draw(&mut app, 70, 50));
        assert!(s.contains("NAVIGATION") && s.contains("ACTIONS"));
    }

    #[test]
    fn server_switcher_rows_are_clickable() {
        let mut app = app();
        app.overlay = OverlayState::ServerSwitcher { selected: 1 };
        let buf = draw(&mut app, 140, 30);
        let s = screen(&buf);
        assert!(s.contains("Switch Server"));
        assert!(s.contains("★ default"));
        assert!(s.contains("@maya (RAM)"));
        assert!(s.contains("https://estado.team.example"));
        let (x, y) = find(&buf, "https://estado.team.example").expect("team row");
        assert_eq!(app.hit_test(x, y), Some(ClickTarget::SelectServer(1)));
        let (x, y) = find(&buf, "http://127.0.0.1:7421").expect("local row");
        assert_eq!(app.hit_test(x, y), Some(ClickTarget::SelectServer(0)));

        app.servers.clear();
        let s = screen(&draw(&mut app, 140, 30));
        assert!(s.contains("estado login"));
    }

    #[test]
    fn composer_shows_title_placeholder_priority_and_step_up_notice() {
        let mut app = app();
        app.overlay = OverlayState::Composer {
            kind: ComposerKind::NewTask,
            input: TextInput::default(),
            priority: 1,
            hint: String::new(),
            pending: None,
            error: None,
        };
        let buf = draw(&mut app, 120, 34);
        let s = screen(&buf);
        assert!(s.contains("Create New Task"));
        assert!(s.contains("Task title"), "placeholder:\n{s}");
        for chip in [" P0 ", " P1 ", " P2 ", " P3 "] {
            assert!(s.contains(chip));
        }
        assert!(s.contains("Tab priority"));
        // Composer has no backdrop-close: a stray click must not discard typed text.
        assert_eq!(app.hit_test(0, 0), None);
        assert!(!has_view_regions(&app));

        app.overlay = OverlayState::Composer {
            kind: ComposerKind::AnswerQuestion {
                question_id: "qst_71".into(),
                code: "Q71".into(),
                title: "Implement deterministic handles now?".into(),
            },
            input: "Yes, ship it".into(),
            priority: 1,
            hint: "Pick (80%): Yes".into(),
            pending: None,
            error: None,
        };
        let s = screen(&draw(&mut app, 120, 34));
        assert!(s.contains("Answer Q71"));
        assert!(s.contains("Implement deterministic handles now?"));
        assert!(s.contains("Yes, ship it"));
        assert!(s.contains("Needs a human session"));
    }

    /// #164: new thread / new room composers; #159 + #164: help lists the Rooms chat keys.
    #[test]
    fn room_and_thread_composers_and_help_list_the_rooms_keys() {
        let mut app = app();
        app.overlay = OverlayState::Composer {
            kind: ComposerKind::NewThread {
                room_id: "rm_general".into(),
                room_label: "#general".into(),
            },
            input: TextInput::default(),
            priority: 0,
            hint: "Starts a thread in #general; you type its first message next.".into(),
            pending: None,
            error: None,
        };
        let s = screen(&draw(&mut app, 120, 34));
        for needle in [
            "New Thread in #general",
            "Thread title",
            "first message next",
            "Enter create",
        ] {
            assert!(
                s.contains(needle),
                "new-thread composer missing {needle}:\n{s}"
            );
        }
        assert!(!s.contains("Needs a human session"));

        app.overlay = OverlayState::Composer {
            kind: ComposerKind::NewRoom,
            input: "Release Planning".into(),
            priority: 0,
            hint: "Slug: #release-planning".into(),
            pending: None,
            error: None,
        };
        let s = screen(&draw(&mut app, 120, 34));
        for needle in [
            "Create Room",
            "Name",
            "Release Planning",
            "Slug: #release-planning",
            "Enter create",
        ] {
            assert!(
                s.contains(needle),
                "new-room composer missing {needle}:\n{s}"
            );
        }

        app.overlay = OverlayState::Help;
        let s = screen(&draw(&mut app, 140, 46));
        for needle in [
            "ROOMS",
            "new thread",
            "new room",
            "back one column",
            "Shift+Tab",
            "toggle all",
        ] {
            assert!(s.contains(needle), "help missing {needle}:\n{s}");
        }
    }

    #[test]
    fn human_step_up_shows_code_uri_and_errors() {
        let mut app = app();
        app.overlay = OverlayState::HumanStepUp {
            action_hint: "answer Q71".into(),
            user_code: "WXYZ-1234".into(),
            verification_uri: "http://127.0.0.1:7421/device".into(),
            error: None,
        };
        let s = screen(&draw(&mut app, 120, 34));
        for needle in [
            "Human Step-Up",
            "answer Q71",
            "WXYZ-1234",
            "http://127.0.0.1:7421/device",
            "Waiting for approval",
            "never",
        ] {
            assert!(s.contains(needle), "step-up missing {needle}:\n{s}");
        }
        assert_eq!(app.hit_test(0, 0), None, "step-up only closes via Esc");

        app.overlay = OverlayState::HumanStepUp {
            action_hint: "answer Q71".into(),
            user_code: "WXYZ-1234".into(),
            verification_uri: "http://127.0.0.1:7421/device".into(),
            error: Some("expired_token".into()),
        };
        let s = screen(&draw(&mut app, 120, 34));
        assert!(s.contains("Step-up failed: expired_token"));
    }

    #[test]
    fn overlays_survive_tiny_terminals() {
        let overlays = [
            OverlayState::Help,
            OverlayState::ServerSwitcher { selected: 0 },
            OverlayState::QuickJump {
                query: TextInput::default(),
                results: Vec::new(),
                selected: 0,
                loading: false,
            },
            OverlayState::Composer {
                kind: ComposerKind::PauseProject,
                input: TextInput::new(&"x".repeat(500)),
                priority: 0,
                hint: String::new(),
                pending: None,
                error: None,
            },
            OverlayState::HumanStepUp {
                action_hint: "pause".into(),
                user_code: "AAAA".into(),
                verification_uri: "http://x".into(),
                error: None,
            },
        ];
        for ov in overlays {
            let mut app = app();
            app.overlay = ov;
            if matches!(app.overlay, OverlayState::QuickJump { .. }) {
                app.rebuild_quick_jump_results();
            }
            for (w, h) in [(30, 8), (50, 12), (24, 6)] {
                let _ = draw(&mut app, w, h);
            }
        }
    }

    #[test]
    fn popup_rect_is_centered_and_clamped() {
        let area = Rect::new(0, 0, 100, 40);
        let r = popup_rect(area, 60, 20);
        assert_eq!((r.x, r.y, r.width, r.height), (20, 10, 60, 20));
        let small = Rect::new(0, 0, 30, 8);
        let r = popup_rect(small, 96, 24);
        assert!(r.width <= 30 && r.height <= 8);
        assert!(r.x + r.width <= 30 && r.y + r.height <= 8);
    }

    #[test]
    fn waiting_and_sending_modals_show_a_spinner() {
        use super::super::charts::spinner;
        use super::super::views::test_support::NOW;
        let frame = spinner(NOW);
        let mut app = app();
        app.overlay = OverlayState::HumanStepUp {
            action_hint: "answer Q71".into(),
            user_code: "WXYZ-1234".into(),
            verification_uri: "http://127.0.0.1:7421/device".into(),
            error: None,
        };
        let s = screen(&draw(&mut app, 120, 34));
        assert!(s.contains(&format!("{frame} Waiting for approval…")), "{s}");

        app.overlay = OverlayState::composer(ComposerKind::NewTask, 2, "");
        if let OverlayState::Composer {
            ref mut pending, ..
        } = app.overlay
        {
            *pending = Some(3);
        }
        let s = screen(&draw(&mut app, 120, 34));
        assert!(s.contains(&format!("{frame} Sending…")), "{s}");

        app.overlay = OverlayState::QuickJump {
            query: "tui".into(),
            results: Vec::new(),
            selected: 0,
            loading: true,
        };
        let s = screen(&draw(&mut app, 120, 34));
        assert!(s.contains(&format!("{frame} searching…")), "{s}");
    }

    fn row_text(buf: &ratatui::buffer::Buffer, y: u16) -> String {
        (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
    }

    /// Rows of column `x` showing a scrollbar thumb.
    fn thumb_rows(buf: &ratatui::buffer::Buffer, x: u16) -> Vec<u16> {
        (0..buf.area.height)
            .filter(|&y| buf[(x, y)].symbol() == "┃")
            .collect()
    }

    #[test]
    fn help_scrolls_with_a_scrollbar_when_it_overflows() {
        let mut app = app();
        app.overlay = OverlayState::Help;
        let buf = draw(&mut app, 120, 20);
        let (x, y) = find(&buf, "Keyboard & Mouse Help").expect("help title");
        let right = row_text(&buf, y)
            .chars()
            .enumerate()
            .filter(|(_, c)| *c == '╮')
            .map(|(i, _)| i as u16)
            .find(|&i| i > x)
            .expect("popup corner");
        let thumb = thumb_rows(&buf, right);
        assert_eq!(thumb.first().copied(), Some(y + 1), "thumb at the top");
        assert!(screen(&buf).contains("scroll"), "scroll hint in the footer");
        assert!(!screen(&buf).contains("never written to disk"));

        app.overlay_scroll = u16::MAX;
        let buf = draw(&mut app, 120, 20);
        assert!(app.overlay_scroll < 60, "clamped: {}", app.overlay_scroll);
        let s = screen(&buf);
        assert!(s.contains("never sends"), "end of the left column:\n{s}");
        let thumb = thumb_rows(&buf, right);
        assert_eq!(thumb.last().copied(), Some(buf.area.height - 3), "{s}");

        // Everything fits on a tall terminal: no thumb, no scrolling.
        app.overlay_scroll = 5;
        let buf = draw(&mut app, 140, 60);
        assert_eq!(app.overlay_scroll, 0);
        assert!(!screen(&buf).contains('┃'));
    }

    #[test]
    fn server_switcher_keeps_the_selection_in_view_and_shows_a_scrollbar() {
        use super::super::state::TuiServerInfo;
        let mut app = app();
        app.servers = (0..30)
            .map(|i| TuiServerInfo {
                name: format!("srv{i:02}"),
                server_url: format!("https://s{i}.example"),
                owner_handle: "maya".into(),
                is_default: i == 0,
                human_handle: None,
            })
            .collect();
        app.overlay = OverlayState::ServerSwitcher { selected: 25 };
        let buf = draw(&mut app, 120, 20);
        let s = screen(&buf);
        let (x, y) = find(&buf, "srv25").unwrap_or_else(|| panic!("selected in view:\n{s}"));
        assert_eq!(app.hit_test(x, y), Some(ClickTarget::SelectServer(25)));
        assert!(
            find(&buf, "https://s0.example").is_none(),
            "scrolled past the top:\n{s}"
        );
        let (tx, ty) = find(&buf, "Switch Server").expect("title");
        let right = row_text(&buf, ty)
            .chars()
            .enumerate()
            .filter(|(i, c)| *c == '╮' && *i as u16 > tx)
            .map(|(i, _)| i as u16)
            .next()
            .expect("popup corner");
        let thumb = thumb_rows(&buf, right);
        assert!(
            !thumb.is_empty() && thumb.first().copied() > Some(ty + 1),
            "thumb partway down:\n{s}"
        );
        app.overlay = OverlayState::ServerSwitcher { selected: 29 };
        let buf = draw(&mut app, 120, 20);
        assert!(find(&buf, "srv29").is_some());
        let thumb = thumb_rows(&buf, right);
        assert_eq!(
            thumb.last().copied(),
            Some(buf.area.height - 3),
            "at the end"
        );
    }
}
