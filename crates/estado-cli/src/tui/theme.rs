//! Semantic colour theme for the terminal app (#157).
//!
//! Every style the TUI draws is routed through here so light *and* dark terminals stay legible:
//! - Body text uses the terminal's own default foreground (`Palette::text` = `Color::Reset`), never
//!   `White`/`Gray`, which vanish or wash out on light backgrounds.
//! - Secondary metadata (timestamps, hints, counts) is the default foreground plus
//!   `Modifier::DIM` instead of `DarkGray`, which is unreadable on dark backgrounds and on a
//!   `DarkGray` selection bar.
//! - The focused selection bar is an explicit accent background with black text and `DIM`
//!   stripped, so every cell of the selected row (metadata included) keeps its contrast no matter
//!   which span colours sit underneath.
//! - Panels and modals use rounded borders; the focused pane gets an accent border and a bold
//!   heading-coloured title, unfocused panes a dim border.
//! - Only the 16 base ANSI colours are used, so the user's terminal scheme picks the exact shade.

use estado_core::domain::{DecisionStatus, TaskStatus};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders};

/// Every colour the TUI uses, grouped by meaning. Future presets (Light, Dracula, Nord,
/// High-Contrast, …) are just more `Palette` values; the style helpers below read only from
/// [`palette()`], so call sites never name raw colours for semantic roles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    /// Body text. `Color::Reset` = the terminal's own foreground (legible on light and dark).
    pub text: Color,
    /// Focus, active items, task links.
    pub accent: Color,
    /// Section headings, key hints, attention titles.
    pub heading: Color,
    /// Secondary hue: decisions, epics, roles.
    pub special: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    /// Softer danger: stalled work, pitfalls.
    pub alert: Color,
    /// Modifier applied to `text` for de-emphasised metadata (instead of a grey colour).
    pub muted_modifier: Modifier,
    /// Text drawn on coloured badges and on the focused selection bar.
    pub on_color: Color,
    /// Background of the focused selection bar.
    pub selection_bg: Color,
    /// Border of the focused pane.
    pub border_focus: Color,
}

/// Default preset: terminal-default text plus `DIM` for muted, base-16 ANSI hues only, so the
/// user's terminal scheme decides the exact shades.
pub const DEFAULT: Palette = Palette {
    text: Color::Reset,
    accent: Color::Cyan,
    heading: Color::Yellow,
    special: Color::Magenta,
    success: Color::Green,
    warning: Color::Yellow,
    danger: Color::Red,
    alert: Color::LightRed,
    muted_modifier: Modifier::DIM,
    on_color: Color::Black,
    selection_bg: Color::Cyan,
    border_focus: Color::Cyan,
};

/// The active palette (only the default preset exists today).
pub fn palette() -> &'static Palette {
    &DEFAULT
}

/// Primary body text.
pub fn text() -> Style {
    Style::default().fg(palette().text)
}

/// Emphasised body text (titles, handles, codes).
pub fn strong() -> Style {
    text().add_modifier(Modifier::BOLD)
}

/// Secondary text (labels, inactive tabs): still the default foreground, just not bold.
pub fn secondary() -> Style {
    text()
}

/// De-emphasised metadata: default foreground + `DIM` (replaces `DarkGray`).
pub fn muted() -> Style {
    text().add_modifier(palette().muted_modifier)
}

/// Plain foreground colour.
pub fn fg(color: Color) -> Style {
    Style::default().fg(color)
}

/// Bold foreground colour.
pub fn bold(color: Color) -> Style {
    fg(color).add_modifier(Modifier::BOLD)
}

/// Accent text.
pub fn accent() -> Style {
    fg(palette().accent)
}

/// Section heading (`MILESTONES`, `DESCRIPTION`, …).
pub fn heading() -> Style {
    bold(palette().heading)
}

/// Key hint (`[?]`, `Ctrl+K`, `Enter`).
pub fn key() -> Style {
    bold(palette().heading)
}

/// `Label: ` prefix of key/value rows.
pub fn label() -> Style {
    secondary().add_modifier(Modifier::BOLD)
}

/// Solid badge/pill: black text on `bg`.
pub fn badge(bg: Color) -> Style {
    Style::default()
        .fg(palette().on_color)
        .bg(bg)
        .add_modifier(Modifier::BOLD)
}

/// Loud badge (PAUSED, error banner, blocking count): white on red.
pub fn danger_badge() -> Style {
    Style::default()
        .fg(Color::White)
        .bg(palette().danger)
        .add_modifier(Modifier::BOLD)
}

/// Pane title: bold heading colour when focused, secondary otherwise.
pub fn title(focused: bool) -> Style {
    if focused { heading() } else { secondary() }
}

/// Pane border: accent when focused, dim default foreground otherwise.
pub fn border(focused: bool) -> Style {
    if focused {
        fg(palette().border_focus)
    } else {
        muted()
    }
}

/// Title "pill" embedded in a rounded top border: `╭─ Board · 5 open ─╮`. Focused panes get an
/// accent chip, unfocused ones bold default text, so focus reads from border *and* title.
pub fn title_pill(title_text: String, focused: bool) -> Line<'static> {
    let chip = if focused {
        badge(palette().border_focus)
    } else {
        strong()
    };
    Line::from(vec![
        Span::styled("─", border(focused)),
        Span::styled(title_text, chip),
    ])
}

/// Rounded panel with the shared focus treatment.
pub fn panel(title_text: String, focused: bool) -> Block<'static> {
    Block::default()
        .title(title_pill(title_text, focused))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border(focused))
}

/// Rounded panel framed in a semantic colour (alerts, approval callouts, modals).
pub fn callout(title_text: String, color: Color) -> Block<'static> {
    Block::default()
        .title(Line::from(vec![
            Span::styled("─", fg(color)),
            Span::styled(title_text, bold(color)),
        ]))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(fg(color))
}

/// Selected list row. Focused: explicit accent bar with black text and `DIM` removed so dim
/// metadata cannot disappear into the bar. Unfocused: bold only (the `▸` marker shows the row).
pub fn selection(focused: bool) -> Style {
    if focused {
        Style::default()
            .fg(palette().on_color)
            .bg(palette().selection_bg)
            .add_modifier(Modifier::BOLD)
            .remove_modifier(palette().muted_modifier)
    } else {
        Style::default().add_modifier(Modifier::BOLD)
    }
}

/// The "current" item of a non-list column (active view, active room): accent + bold, no bar.
pub fn active_item() -> Style {
    bold(palette().accent)
}

/// Empty part of a progress/quota bar.
pub fn bar_track() -> Style {
    muted()
}

/// Board status badge label and style.
pub fn task_status(status: TaskStatus) -> (&'static str, Style) {
    let p = palette();
    match status {
        TaskStatus::InProgress => ("ACTIVE", fg(p.accent)),
        TaskStatus::Stalled => ("STALLED", fg(p.alert)),
        TaskStatus::InReview => ("REVIEW", fg(p.warning)),
        TaskStatus::Failed => ("FAILED", fg(p.danger)),
        TaskStatus::Defined => ("TODO", secondary()),
        TaskStatus::Done => ("DONE", fg(p.success)),
        TaskStatus::Cancelled => ("CANCEL", muted()),
    }
}

/// P0 red · P1 yellow · P2 default text · P3+ dim.
pub fn priority(priority: u8) -> Style {
    let p = palette();
    match priority {
        0 => fg(p.danger),
        1 => fg(p.warning),
        2 => text(),
        _ => muted(),
    }
}

/// Selected priority chip in the New Task composer.
pub fn priority_chip(priority: u8) -> Style {
    let p = palette();
    badge(match priority {
        0 => p.danger,
        1 => p.warning,
        2 => Color::White,
        _ => Color::Gray,
    })
}

/// Confidence of a recommended pick.
pub fn sure(sure: u8) -> Style {
    let p = palette();
    fg(if sure >= 80 {
        p.success
    } else if sure >= 50 {
        p.warning
    } else {
        p.alert
    })
}

pub fn decision_status(status: DecisionStatus) -> Style {
    let p = palette();
    match status {
        DecisionStatus::Accepted => fg(p.success),
        DecisionStatus::Proposed => fg(p.warning),
        DecisionStatus::Superseded => muted(),
        DecisionStatus::Rejected => fg(p.danger),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn muted_text_never_uses_dark_gray() {
        assert_eq!(muted().fg, Some(Color::Reset));
        assert!(muted().add_modifier.contains(Modifier::DIM));
        assert_ne!(text().fg, Some(Color::White));
        assert_eq!(priority(3), muted());
        assert_eq!(task_status(TaskStatus::Cancelled).1, muted());
        assert_eq!(decision_status(DecisionStatus::Superseded), muted());
    }

    #[test]
    fn focused_selection_has_explicit_contrasting_colours_and_strips_dim() {
        let s = selection(true);
        assert_eq!(s.fg, Some(DEFAULT.on_color));
        assert_eq!(s.bg, Some(DEFAULT.selection_bg));
        assert_ne!(s.fg, s.bg);
        assert!(s.sub_modifier.contains(Modifier::DIM));
    }
}
