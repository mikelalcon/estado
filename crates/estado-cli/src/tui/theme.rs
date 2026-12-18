//! Semantic colour theme and switchable presets for the terminal app (#157, #165).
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
//! - The Terminal Default preset uses only the 16 base ANSI colours, so the user's terminal scheme
//!   picks the exact shade.
//!
//! Presets (#165): Terminal Default plus true-colour Light, Dracula, Tokyo Night, Catppuccin
//! (Mocha), Nord and High Contrast. A true-colour preset sets every semantic role itself, paints
//! its own background, and [`recolor`] maps whatever the views still draw in named ANSI colours or
//! the terminal defaults onto the preset after each frame, so every hue follows the theme. The
//! active preset is an atomic index (`T` cycles it at runtime); there is no `static mut`.

use estado_core::domain::{DecisionStatus, TaskStatus};
use ratatui::buffer::{Buffer, Cell};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders};
use std::sync::atomic::{AtomicU8, Ordering};

/// Every colour the TUI uses, grouped by meaning. The style helpers below read only from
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
    /// De-emphasised metadata colour (`Reset` + [`Palette::muted_modifier`] on the default preset).
    pub muted: Color,
    /// Modifier applied to muted text (`DIM` on the default preset, none on true-colour ones).
    pub muted_modifier: Modifier,
    /// Text drawn on coloured badges and on the focused selection bar.
    pub on_color: Color,
    /// Text on the loud danger badge (PAUSED, error banner).
    pub on_danger: Color,
    /// Background of the focused selection bar.
    pub selection_bg: Color,
    /// Border of the focused pane.
    pub border_focus: Color,
    /// Screen background (`Reset` = the terminal's own).
    pub bg: Color,
    /// What the 16 named ANSI colours become (`None`: the terminal's own scheme decides).
    pub ansi: Option<[Color; 16]>,
    /// Progress-bar gradient, left (start) → right (complete).
    pub progress_ramp: [Color; 3],
    /// Usage heat gradient: calm → warning → critical.
    pub heat_ramp: [Color; 3],
}

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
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
    muted: Color::Reset,
    muted_modifier: Modifier::DIM,
    on_color: Color::Black,
    on_danger: Color::White,
    selection_bg: Color::Cyan,
    border_focus: Color::Cyan,
    bg: Color::Reset,
    ansi: None,
    progress_ramp: [Color::Magenta, Color::Cyan, Color::Green],
    heat_ramp: [Color::Green, Color::Yellow, Color::Red],
};

/// Light: GitHub-light inspired; every hue is dark enough to read on white.
pub const LIGHT: Palette = Palette {
    text: rgb(0x1F2328),
    accent: rgb(0x0969DA),
    heading: rgb(0x9A6700),
    special: rgb(0x8250DF),
    success: rgb(0x1A7F37),
    warning: rgb(0x9A6700),
    danger: rgb(0xCF222E),
    alert: rgb(0xBC4C00),
    muted: rgb(0x59636E),
    muted_modifier: Modifier::empty(),
    on_color: rgb(0xFFFFFF),
    on_danger: rgb(0xFFFFFF),
    selection_bg: rgb(0x0969DA),
    border_focus: rgb(0x0969DA),
    bg: rgb(0xFFFFFF),
    // `Gray`/`White` stay mid/dark greys: views use them for neutral text and chips.
    ansi: Some([
        rgb(0x24292F),
        rgb(0xCF222E),
        rgb(0x116329),
        rgb(0x9A6700),
        rgb(0x0969DA),
        rgb(0x8250DF),
        rgb(0x1B7C83),
        rgb(0x57606A),
        rgb(0x6E7781),
        rgb(0xA40E26),
        rgb(0x1A7F37),
        rgb(0x7D4E00),
        rgb(0x0550AE),
        rgb(0x6639BA),
        rgb(0x136061),
        rgb(0x424A53),
    ]),
    progress_ramp: [rgb(0x8250DF), rgb(0x0969DA), rgb(0x1A7F37)],
    heat_ramp: [rgb(0x1A7F37), rgb(0x9A6700), rgb(0xCF222E)],
};

/// Dracula (draculatheme.com). Muted is the comment purple lifted from `#6272A4` to `#7B83AD`
/// so it clears 3:1 on the background with margin.
pub const DRACULA: Palette = Palette {
    text: rgb(0xF8F8F2),
    accent: rgb(0x8BE9FD),
    heading: rgb(0xF1FA8C),
    special: rgb(0xBD93F9),
    success: rgb(0x50FA7B),
    warning: rgb(0xFFB86C),
    danger: rgb(0xFF5555),
    alert: rgb(0xFF6E6E),
    muted: rgb(0x7B83AD),
    muted_modifier: Modifier::empty(),
    on_color: rgb(0x282A36),
    on_danger: rgb(0x282A36),
    selection_bg: rgb(0xBD93F9),
    border_focus: rgb(0xBD93F9),
    bg: rgb(0x282A36),
    ansi: Some([
        rgb(0x21222C),
        rgb(0xFF5555),
        rgb(0x50FA7B),
        rgb(0xF1FA8C),
        rgb(0xBD93F9),
        rgb(0xFF79C6),
        rgb(0x8BE9FD),
        rgb(0xBFBFBF),
        rgb(0x7B83AD),
        rgb(0xFF6E6E),
        rgb(0x69FF94),
        rgb(0xFFFFA5),
        rgb(0xD6ACFF),
        rgb(0xFF92DF),
        rgb(0xA4FFFF),
        rgb(0xFFFFFF),
    ]),
    progress_ramp: [rgb(0xBD93F9), rgb(0x8BE9FD), rgb(0x50FA7B)],
    heat_ramp: [rgb(0x50FA7B), rgb(0xFFB86C), rgb(0xFF5555)],
};

/// Tokyo Night ("night" variant). Muted lifts `dark5` slightly for 3:1+.
pub const TOKYO_NIGHT: Palette = Palette {
    text: rgb(0xC0CAF5),
    accent: rgb(0x7AA2F7),
    heading: rgb(0xE0AF68),
    special: rgb(0xBB9AF7),
    success: rgb(0x9ECE6A),
    warning: rgb(0xE0AF68),
    danger: rgb(0xF7768E),
    alert: rgb(0xFF9E64),
    muted: rgb(0x787FA8),
    muted_modifier: Modifier::empty(),
    on_color: rgb(0x1A1B26),
    on_danger: rgb(0x1A1B26),
    selection_bg: rgb(0x7AA2F7),
    border_focus: rgb(0x7AA2F7),
    bg: rgb(0x1A1B26),
    ansi: Some([
        rgb(0x15161E),
        rgb(0xF7768E),
        rgb(0x9ECE6A),
        rgb(0xE0AF68),
        rgb(0x7AA2F7),
        rgb(0xBB9AF7),
        rgb(0x7DCFFF),
        rgb(0xA9B1D6),
        rgb(0x787FA8),
        rgb(0xFF899D),
        rgb(0x9FE044),
        rgb(0xFABA4A),
        rgb(0x8DB0FF),
        rgb(0xC7A9FF),
        rgb(0xA4DAFF),
        rgb(0xC0CAF5),
    ]),
    progress_ramp: [rgb(0xBB9AF7), rgb(0x7AA2F7), rgb(0x9ECE6A)],
    heat_ramp: [rgb(0x9ECE6A), rgb(0xE0AF68), rgb(0xF7768E)],
};

/// Catppuccin Mocha. Muted is `overlay2`; bright black uses it too (`surface2` is too dark for
/// text).
pub const CATPPUCCIN: Palette = Palette {
    text: rgb(0xCDD6F4),
    accent: rgb(0x89B4FA),
    heading: rgb(0xF9E2AF),
    special: rgb(0xCBA6F7),
    success: rgb(0xA6E3A1),
    warning: rgb(0xFAB387),
    danger: rgb(0xF38BA8),
    alert: rgb(0xEBA0AC),
    muted: rgb(0x9399B2),
    muted_modifier: Modifier::empty(),
    on_color: rgb(0x1E1E2E),
    on_danger: rgb(0x1E1E2E),
    selection_bg: rgb(0x89B4FA),
    border_focus: rgb(0x89B4FA),
    bg: rgb(0x1E1E2E),
    ansi: Some([
        rgb(0x45475A),
        rgb(0xF38BA8),
        rgb(0xA6E3A1),
        rgb(0xF9E2AF),
        rgb(0x89B4FA),
        rgb(0xF5C2E7),
        rgb(0x94E2D5),
        rgb(0xBAC2DE),
        rgb(0x9399B2),
        rgb(0xF38BA8),
        rgb(0xA6E3A1),
        rgb(0xF9E2AF),
        rgb(0x89B4FA),
        rgb(0xF5C2E7),
        rgb(0x94E2D5),
        rgb(0xA6ADC8),
    ]),
    progress_ramp: [rgb(0xCBA6F7), rgb(0x89B4FA), rgb(0xA6E3A1)],
    heat_ramp: [rgb(0xA6E3A1), rgb(0xFAB387), rgb(0xF38BA8)],
};

/// Nord (nordtheme.com). `nord3` comments and `nord11` red are lifted to clear 3:1 on `nord0`.
pub const NORD: Palette = Palette {
    text: rgb(0xD8DEE9),
    accent: rgb(0x88C0D0),
    heading: rgb(0xEBCB8B),
    special: rgb(0xB48EAD),
    success: rgb(0xA3BE8C),
    warning: rgb(0xEBCB8B),
    danger: rgb(0xD57780),
    alert: rgb(0xD08770),
    muted: rgb(0x9AA3B5),
    muted_modifier: Modifier::empty(),
    on_color: rgb(0x2E3440),
    on_danger: rgb(0x2E3440),
    selection_bg: rgb(0x88C0D0),
    border_focus: rgb(0x88C0D0),
    bg: rgb(0x2E3440),
    ansi: Some([
        rgb(0x3B4252),
        rgb(0xD57780),
        rgb(0xA3BE8C),
        rgb(0xEBCB8B),
        rgb(0x81A1C1),
        rgb(0xB48EAD),
        rgb(0x88C0D0),
        rgb(0xE5E9F0),
        rgb(0x9AA3B5),
        rgb(0xD57780),
        rgb(0xA3BE8C),
        rgb(0xEBCB8B),
        rgb(0x81A1C1),
        rgb(0xB48EAD),
        rgb(0x8FBCBB),
        rgb(0xECEFF4),
    ]),
    progress_ramp: [rgb(0x81A1C1), rgb(0x88C0D0), rgb(0xA3BE8C)],
    heat_ramp: [rgb(0xA3BE8C), rgb(0xEBCB8B), rgb(0xD57780)],
};

/// High Contrast: white on black, saturated hues, yellow selection bar.
pub const HIGH_CONTRAST: Palette = Palette {
    text: rgb(0xFFFFFF),
    accent: rgb(0x00FFFF),
    heading: rgb(0xFFFF00),
    special: rgb(0xFF80FF),
    success: rgb(0x00FF00),
    warning: rgb(0xFFFF00),
    danger: rgb(0xFF5050),
    alert: rgb(0xFF9933),
    muted: rgb(0xC8C8C8),
    muted_modifier: Modifier::empty(),
    on_color: rgb(0x000000),
    on_danger: rgb(0x000000),
    selection_bg: rgb(0xFFFF00),
    border_focus: rgb(0x00FFFF),
    bg: rgb(0x000000),
    ansi: Some([
        rgb(0x000000),
        rgb(0xFF5050),
        rgb(0x00FF00),
        rgb(0xFFFF00),
        rgb(0x6FA8FF),
        rgb(0xFF66FF),
        rgb(0x00FFFF),
        rgb(0xE0E0E0),
        rgb(0xC8C8C8),
        rgb(0xFF8080),
        rgb(0x66FF66),
        rgb(0xFFFF66),
        rgb(0x99C2FF),
        rgb(0xFF99FF),
        rgb(0x66FFFF),
        rgb(0xFFFFFF),
    ]),
    progress_ramp: [rgb(0x6FA8FF), rgb(0x00FFFF), rgb(0x00FF00)],
    heat_ramp: [rgb(0x00FF00), rgb(0xFFFF00), rgb(0xFF5050)],
};

/// A named colour preset (#165). `T` cycles them in [`Preset::ALL`] order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Preset {
    #[default]
    TerminalDefault,
    Light,
    Dracula,
    TokyoNight,
    Catppuccin,
    Nord,
    HighContrast,
}

impl Preset {
    pub const ALL: [Preset; 7] = [
        Preset::TerminalDefault,
        Preset::Light,
        Preset::Dracula,
        Preset::TokyoNight,
        Preset::Catppuccin,
        Preset::Nord,
        Preset::HighContrast,
    ];

    /// Display name (header, status banner).
    pub fn name(self) -> &'static str {
        match self {
            Preset::TerminalDefault => "Terminal Default",
            Preset::Light => "Light",
            Preset::Dracula => "Dracula",
            Preset::TokyoNight => "Tokyo Night",
            Preset::Catppuccin => "Catppuccin Mocha",
            Preset::Nord => "Nord",
            Preset::HighContrast => "High Contrast",
        }
    }

    /// Stable id used by `--theme` and the settings file.
    pub fn slug(self) -> &'static str {
        match self {
            Preset::TerminalDefault => "default",
            Preset::Light => "light",
            Preset::Dracula => "dracula",
            Preset::TokyoNight => "tokyo-night",
            Preset::Catppuccin => "catppuccin",
            Preset::Nord => "nord",
            Preset::HighContrast => "high-contrast",
        }
    }

    pub fn palette(self) -> &'static Palette {
        match self {
            Preset::TerminalDefault => &DEFAULT,
            Preset::Light => &LIGHT,
            Preset::Dracula => &DRACULA,
            Preset::TokyoNight => &TOKYO_NIGHT,
            Preset::Catppuccin => &CATPPUCCIN,
            Preset::Nord => &NORD,
            Preset::HighContrast => &HIGH_CONTRAST,
        }
    }

    fn index(self) -> usize {
        Preset::ALL.iter().position(|p| *p == self).unwrap_or(0)
    }

    /// The next preset, wrapping around (`T`).
    pub fn next(self) -> Preset {
        Preset::ALL[(self.index() + 1) % Preset::ALL.len()]
    }

    /// Parse a slug or display name, case-insensitively; spaces and `_` count as `-`.
    pub fn from_name(name: &str) -> Option<Preset> {
        let norm: String = name
            .trim()
            .chars()
            .map(|c| match c {
                ' ' | '_' => '-',
                c => c.to_ascii_lowercase(),
            })
            .collect();
        let alias = match norm.as_str() {
            "terminal" | "terminal-default" => Some(Preset::TerminalDefault),
            "tokyonight" => Some(Preset::TokyoNight),
            "catppuccin-mocha" | "mocha" => Some(Preset::Catppuccin),
            "highcontrast" | "hc" => Some(Preset::HighContrast),
            _ => None,
        };
        alias.or_else(|| {
            Preset::ALL.into_iter().find(|p| {
                p.slug() == norm || p.name().to_ascii_lowercase().replace(' ', "-") == norm
            })
        })
    }

    /// Clap value parser for `--theme`: unknown names list the valid ones.
    pub fn parse_arg(name: &str) -> Result<Preset, String> {
        Preset::from_name(name).ok_or_else(|| {
            format!(
                "unknown theme {name:?}; valid themes: {}",
                Preset::ALL.map(Preset::slug).join(", ")
            )
        })
    }
}

/// Active preset index into [`Preset::ALL`].
static ACTIVE: AtomicU8 = AtomicU8::new(0);

#[cfg(test)]
thread_local! {
    /// Tests run in parallel threads: each test thread gets its own active preset so switching
    /// themes in one test never races another (production uses only [`ACTIVE`]).
    static TEST_ACTIVE: std::cell::Cell<Option<Preset>> = const { std::cell::Cell::new(None) };
}

/// Make `preset` the active palette (the renderer sets it from `TuiApp::theme` every frame).
pub fn set_preset(preset: Preset) {
    #[cfg(test)]
    TEST_ACTIVE.with(|c| c.set(Some(preset)));
    #[cfg(not(test))]
    ACTIVE.store(preset.index() as u8, Ordering::Relaxed);
}

/// The active preset.
pub fn active_preset() -> Preset {
    #[cfg(test)]
    if let Some(p) = TEST_ACTIVE.with(std::cell::Cell::get) {
        return p;
    }
    Preset::ALL[usize::from(ACTIVE.load(Ordering::Relaxed)) % Preset::ALL.len()]
}

/// Forget this test thread's preset override (back to [`ACTIVE`], i.e. Terminal Default).
#[cfg(test)]
pub fn clear_test_preset() {
    TEST_ACTIVE.with(|c| c.set(None));
}

/// The active palette.
pub fn palette() -> &'static Palette {
    active_preset().palette()
}

/// Slot of a named ANSI colour in [`Palette::ansi`].
fn ansi_slot(color: Color) -> Option<usize> {
    Some(match color {
        Color::Black => 0,
        Color::Red => 1,
        Color::Green => 2,
        Color::Yellow => 3,
        Color::Blue => 4,
        Color::Magenta => 5,
        Color::Cyan => 6,
        Color::Gray => 7,
        Color::DarkGray => 8,
        Color::LightRed => 9,
        Color::LightGreen => 10,
        Color::LightYellow => 11,
        Color::LightBlue => 12,
        Color::LightMagenta => 13,
        Color::LightCyan => 14,
        Color::White => 15,
        Color::Indexed(i) if i < 16 => usize::from(i),
        _ => return None,
    })
}

/// Repaint a drawn frame in the active preset (#165): named ANSI colours become the preset's,
/// the terminal default fg/bg become its text/background, and `DIM` default text becomes its
/// explicit muted colour. Terminal Default leaves the buffer untouched.
pub fn recolor(buf: &mut Buffer) {
    let p = palette();
    let Some(ansi) = p.ansi.as_ref() else {
        return;
    };
    for cell in &mut buf.content {
        recolor_cell(cell, p, ansi);
    }
}

fn recolor_cell(cell: &mut Cell, p: &Palette, ansi: &[Color; 16]) {
    let map = |c: Color| ansi_slot(c).map_or(c, |i| ansi[i]);
    cell.fg = match cell.fg {
        Color::Reset if cell.modifier.contains(Modifier::DIM) => {
            cell.modifier.remove(Modifier::DIM);
            p.muted
        }
        Color::Reset => p.text,
        c => map(c),
    };
    cell.bg = match cell.bg {
        Color::Reset => p.bg,
        c => map(c),
    };
}

/// Colour at position `t` (0 = start, 1 = end) along a 3-stop ramp. True-colour stops blend
/// smoothly; ANSI stops (Terminal Default) step through thirds.
pub fn ramp(stops: &[Color; 3], t: f64) -> Color {
    let t = t.clamp(0.0, 1.0);
    let rgb = |c: Color| match c {
        Color::Rgb(r, g, b) => Some((r, g, b)),
        _ => None,
    };
    match (rgb(stops[0]), rgb(stops[1]), rgb(stops[2])) {
        (Some(a), Some(b), Some(c)) => {
            let (from, to, local) = if t <= 0.5 {
                (a, b, t * 2.0)
            } else {
                (b, c, (t - 0.5) * 2.0)
            };
            let mix =
                |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * local).round() as u8;
            Color::Rgb(mix(from.0, to.0), mix(from.1, to.1), mix(from.2, to.2))
        }
        _ => stops[((t * 3.0) as usize).min(2)],
    }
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

/// De-emphasised metadata: default foreground + `DIM` (replaces `DarkGray`), or the preset's
/// explicit muted colour.
pub fn muted() -> Style {
    let p = palette();
    Style::default().fg(p.muted).add_modifier(p.muted_modifier)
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

/// Inline `code` in Markdown bodies (#161).
pub fn code() -> Style {
    fg(palette().special)
}

/// An `@handle` inside message text.
pub fn mention() -> Style {
    bold(Color::Yellow)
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
    let p = palette();
    Style::default()
        .fg(p.on_danger)
        .bg(p.danger)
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

/// Title "pill" embedded in a rounded top border: `╭─ Board ─╮`. Focused panes get an accent
/// chip, unfocused ones bold default text, so focus reads from border *and* title.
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

/// Right-aligned metadata for a pane's top border (`… 5 open / 7 ─╮`, #167): counts and
/// filters live here instead of in the title. Ends on a border dash so the corner joins.
pub fn title_meta(meta: String, focused: bool) -> Line<'static> {
    Line::from(vec![
        Span::styled(meta, muted()),
        Span::styled("─", border(focused)),
    ])
    .right_aligned()
}

/// Right-aligned key hints for a pane's bottom border (`╰── → focus · c chat ─╯`, #167).
pub fn hints_line(hints: &[(&str, &str)], focused: bool) -> Line<'static> {
    list_footer(hints, None, focused).unwrap_or_default()
}

/// Bottom border of a list pane (#161): its key hints, then the cursor's `idx/total`,
/// right-aligned (`╰── n new thread · 3/12 ─╯`). `None` when there is neither.
pub fn list_footer(
    hints: &[(&str, &str)],
    pos: Option<(usize, usize)>,
    focused: bool,
) -> Option<Line<'static>> {
    if hints.is_empty() && pos.is_none() {
        return None;
    }
    let mut spans = vec![Span::styled(" ", muted())];
    for (i, (k, label)) in hints.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" · ", muted()));
        }
        spans.push(Span::styled((*k).to_string(), key()));
        spans.push(Span::styled(format!(" {label}"), muted()));
    }
    if let Some((idx, total)) = pos {
        if !hints.is_empty() {
            spans.push(Span::styled(" · ", muted()));
        }
        let style = if focused { strong() } else { secondary() };
        spans.push(Span::styled(format!("{idx}/{total}"), style));
    }
    spans.push(Span::styled(" ", muted()));
    spans.push(Span::styled("─", border(focused)));
    Some(Line::from(spans).right_aligned())
}

/// Rounded panel with the shared focus treatment.
pub fn panel(title_text: String, focused: bool) -> Block<'static> {
    Block::default()
        .title(title_pill(title_text, focused))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border(focused))
}

/// [`panel`] plus right-aligned `meta` in the top border (#167). The meta is dropped when the
/// pane is too narrow to show it next to the title.
pub fn panel_with_meta(
    title_text: String,
    meta: String,
    focused: bool,
    width: u16,
) -> Block<'static> {
    let need = Span::raw(&title_text).width() + Span::raw(&meta).width() + 5;
    let block = panel(title_text, focused);
    if meta.is_empty() || need > usize::from(width) {
        block
    } else {
        block.title(title_meta(meta, focused))
    }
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

// ---------------------------------------------------------------------------
// Shared walls between side-by-side panes (#167)
// ---------------------------------------------------------------------------

const UP: u8 = 1;
const DOWN: u8 = 2;
const LEFT: u8 = 4;
const RIGHT: u8 = 8;

/// Which directions a box-drawing glyph connects to (`None`: not a border glyph).
fn arms(symbol: &str) -> Option<u8> {
    Some(match symbol {
        "│" => UP | DOWN,
        "─" => LEFT | RIGHT,
        "╭" | "┌" => DOWN | RIGHT,
        "╮" | "┐" => DOWN | LEFT,
        "╰" | "└" => UP | RIGHT,
        "╯" | "┘" => UP | LEFT,
        "├" => UP | DOWN | RIGHT,
        "┤" => UP | DOWN | LEFT,
        "┬" => LEFT | RIGHT | DOWN,
        "┴" => LEFT | RIGHT | UP,
        "┼" => UP | DOWN | LEFT | RIGHT,
        _ => return None,
    })
}

/// The (rounded-corner) glyph joining `mask`'s directions.
fn glyph(mask: u8) -> &'static str {
    match mask {
        m if m == DOWN | RIGHT => "╭",
        m if m == DOWN | LEFT => "╮",
        m if m == UP | RIGHT => "╰",
        m if m == UP | LEFT => "╯",
        m if m == UP | DOWN | RIGHT => "├",
        m if m == UP | DOWN | LEFT => "┤",
        m if m == LEFT | RIGHT | DOWN => "┬",
        m if m == LEFT | RIGHT | UP => "┴",
        m if m == UP | DOWN | LEFT | RIGHT => "┼",
        m if m & (LEFT | RIGHT) != 0 && m & (UP | DOWN) == 0 => "─",
        _ => "│",
    }
}

/// A wall shared by two adjacent panes (#167): a column between side-by-side panes or a row
/// between stacked ones. Captured after the first pane was drawn and before the second one draws
/// its own border over it, then [`SharedWall::join`]ed into a single divider.
pub struct SharedWall {
    /// `(x, y)` of each captured cell, in order along the wall.
    at: Vec<(u16, u16)>,
    cells: Vec<Cell>,
    vertical: bool,
}

impl SharedWall {
    /// Remember column `x`, rows `y..y + height`, as the left side drew it.
    pub fn column(buf: &Buffer, x: u16, y: u16, height: u16) -> Self {
        let at = (y..y.saturating_add(height)).map(|yy| (x, yy)).collect();
        Self::capture(buf, at, true)
    }

    /// Remember row `y`, columns `x..x + width`, as the upper side drew it.
    pub fn row(buf: &Buffer, x: u16, y: u16, width: u16) -> Self {
        let at = (x..x.saturating_add(width)).map(|xx| (xx, y)).collect();
        Self::capture(buf, at, false)
    }

    fn capture(buf: &Buffer, at: Vec<(u16, u16)>, vertical: bool) -> Self {
        let area = buf.area;
        let at: Vec<(u16, u16)> = at
            .into_iter()
            .filter(|&(x, y)| x < area.right() && y < area.bottom())
            .collect();
        let cells = at.iter().map(|&p| buf[p].clone()).collect();
        Self {
            at,
            cells,
            vertical,
        }
    }

    /// Merge both sides into one wall: each cell keeps the union of the glyph arms drawn on
    /// either side (`╮`+`╭` = `┬`, `│`+`╭` = `├`), column cells the second pane left blank keep
    /// the first side's wall, title text drawn over the wall stays, and the two ends only reach
    /// past the wall where the screen continues the line. `style`, when given, recolours the
    /// wall's line glyphs (e.g. accent when either side has focus).
    pub fn join(self, buf: &mut Buffer, style: Option<Style>) {
        let n = self.at.len();
        let (back, fwd) = if self.vertical {
            (UP, DOWN)
        } else {
            (LEFT, RIGHT)
        };
        let area = buf.area;
        let vertical = self.vertical;
        // The neighbour just before / after the wall along its own axis.
        let step = move |(x, y): (u16, u16), forward: bool| -> Option<(u16, u16)> {
            let (x, y) = match (vertical, forward) {
                (true, false) => (Some(x), y.checked_sub(1)),
                (true, true) => (Some(x), y.checked_add(1)),
                (false, false) => (x.checked_sub(1), Some(y)),
                (false, true) => (x.checked_add(1), Some(y)),
            };
            let (x, y) = (x?, y?);
            (x < area.right() && y < area.bottom()).then_some((x, y))
        };
        for (i, (pos, before)) in self.at.iter().copied().zip(self.cells).enumerate() {
            let after_sym = buf[pos].symbol().to_string();
            let mut mask = match (arms(before.symbol()), arms(&after_sym)) {
                (Some(b), Some(a)) => b | a,
                // A column the second pane left blank (e.g. a tab row drawn from the wall
                // column) keeps the wall; on a row, blanks are title padding and stay.
                (Some(_), None) if vertical && after_sym.trim().is_empty() => {
                    buf[pos] = before;
                    if let Some(s) = style {
                        restyle(&mut buf[pos], s);
                    }
                    continue;
                }
                (None, Some(a)) => a,
                // Title text over the wall, or no wall at all here.
                _ => continue,
            };
            let reaches = |p: Option<(u16, u16)>, arm: u8| {
                p.and_then(|p| arms(buf[p].symbol()))
                    .is_some_and(|m| m & arm != 0)
            };
            if i == 0 && !reaches(step(pos, false), fwd) {
                mask &= !back;
            }
            if i + 1 == n && !reaches(step(pos, true), back) {
                mask &= !fwd;
            }
            let cell = &mut buf[pos];
            cell.set_symbol(glyph(mask));
            if let Some(s) = style {
                restyle(cell, s);
            }
        }
    }
}

fn restyle(cell: &mut Cell, style: Style) {
    cell.modifier = Modifier::empty();
    cell.set_style(style);
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    fn rgb_of(c: Color) -> (u8, u8, u8) {
        match c {
            Color::Rgb(r, g, b) => (r, g, b),
            other => panic!("{other:?} is not a true colour"),
        }
    }

    /// WCAG 2 relative luminance.
    fn luminance(c: Color) -> f64 {
        let (r, g, b) = rgb_of(c);
        let lin = |v: u8| {
            let s = f64::from(v) / 255.0;
            if s <= 0.040_45 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * lin(r) + 0.7152 * lin(g) + 0.0722 * lin(b)
    }

    /// WCAG 2 contrast ratio (1–21).
    fn contrast(a: Color, b: Color) -> f64 {
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn muted_text_never_uses_dark_gray() {
        clear_test_preset();
        assert_eq!(muted().fg, Some(Color::Reset));
        assert!(muted().add_modifier.contains(Modifier::DIM));
        assert_ne!(text().fg, Some(Color::White));
        assert_eq!(priority(3), muted());
        assert_eq!(task_status(TaskStatus::Cancelled).1, muted());
        assert_eq!(decision_status(DecisionStatus::Superseded), muted());
    }

    #[test]
    fn focused_selection_has_explicit_contrasting_colours_and_strips_dim() {
        clear_test_preset();
        let s = selection(true);
        assert_eq!(s.fg, Some(DEFAULT.on_color));
        assert_eq!(s.bg, Some(DEFAULT.selection_bg));
        assert_ne!(s.fg, s.bg);
        assert!(s.sub_modifier.contains(Modifier::DIM));
    }

    // -- #165 presets ---------------------------------------------------------------------

    #[test]
    fn presets_cycle_through_all_seven_and_wrap() {
        let mut seen = vec![Preset::TerminalDefault];
        let mut p = Preset::TerminalDefault;
        for _ in 1..Preset::ALL.len() {
            p = p.next();
            seen.push(p);
        }
        assert_eq!(seen, Preset::ALL.to_vec());
        assert_eq!(p.next(), Preset::TerminalDefault, "wraps around");
        let names: Vec<&str> = Preset::ALL.iter().map(|p| p.name()).collect();
        assert_eq!(
            names,
            [
                "Terminal Default",
                "Light",
                "Dracula",
                "Tokyo Night",
                "Catppuccin Mocha",
                "Nord",
                "High Contrast"
            ]
        );
    }

    #[test]
    fn preset_names_parse_case_insensitively_with_aliases() {
        for p in Preset::ALL {
            assert_eq!(Preset::from_name(p.slug()), Some(p), "slug {}", p.slug());
            assert_eq!(Preset::from_name(p.name()), Some(p), "name {}", p.name());
            assert_eq!(
                Preset::from_name(&p.slug().to_uppercase()),
                Some(p),
                "upper {}",
                p.slug()
            );
        }
        assert_eq!(Preset::from_name(" Tokyo_Night "), Some(Preset::TokyoNight));
        assert_eq!(Preset::from_name("mocha"), Some(Preset::Catppuccin));
        assert_eq!(Preset::from_name("terminal"), Some(Preset::TerminalDefault));
        assert_eq!(Preset::from_name("hc"), Some(Preset::HighContrast));
        assert_eq!(Preset::from_name("solarized"), None);
        assert_eq!(Preset::from_name(""), None);
    }

    #[test]
    fn unknown_theme_error_lists_every_valid_name() {
        assert_eq!(Preset::parse_arg("nord"), Ok(Preset::Nord));
        let err = Preset::parse_arg("solarized").unwrap_err();
        assert!(err.contains("\"solarized\""), "{err}");
        for p in Preset::ALL {
            assert!(err.contains(p.slug()), "{err} lacks {}", p.slug());
        }
    }

    #[test]
    fn active_preset_switches_at_runtime() {
        set_preset(Preset::Dracula);
        assert_eq!(active_preset(), Preset::Dracula);
        assert_eq!(palette(), &DRACULA);
        assert_eq!(muted().fg, Some(DRACULA.muted));
        assert!(!muted().add_modifier.contains(Modifier::DIM));
        assert_eq!(danger_badge().fg, Some(DRACULA.on_danger));
        set_preset(Preset::TerminalDefault);
        assert_eq!(palette(), &DEFAULT);
        clear_test_preset();
    }

    /// Terminal Default draws with the terminal's own colours (`Reset` + named ANSI), whose RGB
    /// values we cannot know, so contrast is the terminal scheme's job; we only check that it
    /// keeps deferring to the terminal and that its pairs are distinct.
    #[test]
    fn terminal_default_defers_to_the_terminal_scheme() {
        let p = Preset::TerminalDefault.palette();
        assert_eq!(p.ansi, None);
        assert_eq!(
            (p.text, p.bg, p.muted),
            (Color::Reset, Color::Reset, Color::Reset)
        );
        assert!(p.muted_modifier.contains(Modifier::DIM));
        assert_ne!(p.on_color, p.selection_bg);
        assert_ne!(p.on_danger, p.danger);
        let named = |c: Color| ansi_slot(c).is_some() || c == Color::Reset;
        for c in [
            p.accent, p.heading, p.special, p.success, p.warning, p.danger, p.alert,
        ] {
            assert!(named(c), "{c:?} must be a named ANSI colour");
        }
    }

    /// Every true-colour preset keeps body text ≥ 4.5:1, selection/headings/key hints ≥ 4.5:1,
    /// and muted text, badges, semantic hues and every remapped ANSI colour ≥ 3:1 (WCAG 2).
    #[test]
    fn every_true_colour_preset_meets_wcag_contrast_minimums() {
        for preset in Preset::ALL.into_iter().skip(1) {
            let p = preset.palette();
            let ansi = p.ansi.expect("true-colour preset maps ANSI");
            let mut checks = vec![
                ("text/bg", p.text, p.bg, 4.5),
                ("selection", p.on_color, p.selection_bg, 4.5),
                ("heading & key hints/bg", p.heading, p.bg, 4.5),
                ("muted/bg", p.muted, p.bg, 3.0),
                ("danger badge", p.on_danger, p.danger, 3.0),
            ];
            for (role, c) in [
                ("accent", p.accent),
                ("special", p.special),
                ("success", p.success),
                ("warning", p.warning),
                ("danger", p.danger),
                ("alert", p.alert),
                ("border_focus", p.border_focus),
            ] {
                checks.push((role, c, p.bg, 3.0));
                checks.push((role, p.on_color, c, 3.0));
            }
            for (i, c) in ansi.iter().enumerate().skip(1) {
                checks.push(("ansi/bg", *c, p.bg, 3.0));
                checks.push(("badge on ansi", p.on_color, *c, 3.0));
                let _ = i;
            }
            for c in p.progress_ramp.iter().chain(&p.heat_ramp) {
                checks.push(("ramp/bg", *c, p.bg, 3.0));
            }
            if preset == Preset::HighContrast {
                checks.push(("high-contrast text/bg", p.text, p.bg, 7.0));
                checks.push(("high-contrast muted/bg", p.muted, p.bg, 7.0));
            }
            let mut report = Vec::new();
            for (what, a, b, min) in checks {
                let ratio = contrast(a, b);
                report.push(format!("{what} {ratio:.2}"));
                assert!(
                    ratio >= min,
                    "{}: {what} {a:?} on {b:?} is {ratio:.2}:1 (< {min})",
                    preset.name()
                );
            }
            println!("{}: {}", preset.name(), report[..5].join(", "));
        }
    }

    #[test]
    fn recolor_maps_named_ansi_and_terminal_defaults_into_the_preset() {
        let area = Rect::new(0, 0, 4, 1);
        let mut buf = Buffer::empty(area);
        buf[(0, 0)].set_fg(Color::Cyan);
        buf[(1, 0)].set_style(Style::default().add_modifier(Modifier::DIM));
        buf[(2, 0)]
            .set_fg(Color::Rgb(1, 2, 3))
            .set_bg(Color::Yellow);
        let untouched = buf.clone();

        set_preset(Preset::TerminalDefault);
        recolor(&mut buf);
        assert_eq!(
            buf, untouched,
            "Terminal Default keeps the terminal's colours"
        );

        set_preset(Preset::Nord);
        recolor(&mut buf);
        let ansi = NORD.ansi.expect("nord ansi");
        assert_eq!((buf[(0, 0)].fg, buf[(0, 0)].bg), (ansi[6], NORD.bg));
        assert_eq!(buf[(1, 0)].fg, NORD.muted, "DIM default text becomes muted");
        assert!(!buf[(1, 0)].modifier.contains(Modifier::DIM));
        assert_eq!(
            buf[(2, 0)].fg,
            Color::Rgb(1, 2, 3),
            "true colour passes through"
        );
        assert_eq!(buf[(2, 0)].bg, ansi[3]);
        assert_eq!(buf[(3, 0)].fg, NORD.text);
        clear_test_preset();
    }

    #[test]
    fn ramp_blends_true_colour_and_steps_ansi() {
        let stops = [rgb(0x000000), rgb(0x808080), rgb(0xFFFFFF)];
        assert_eq!(ramp(&stops, 0.0), rgb(0x000000));
        assert_eq!(ramp(&stops, 0.25), rgb(0x404040));
        assert_eq!(ramp(&stops, 1.0), rgb(0xFFFFFF));
        let ansi = DEFAULT.progress_ramp;
        assert_eq!(ramp(&ansi, 0.1), ansi[0]);
        assert_eq!(ramp(&ansi, 0.5), ansi[1]);
        assert_eq!(ramp(&ansi, 0.9), ansi[2]);
    }

    #[test]
    fn shared_wall_merges_corners_into_junctions() {
        assert_eq!(glyph(arms("╮").unwrap() | arms("╭").unwrap()), "┬");
        assert_eq!(glyph(arms("╯").unwrap() | arms("╰").unwrap()), "┴");
        assert_eq!(glyph(arms("│").unwrap() | arms("╭").unwrap()), "├");
        assert_eq!(glyph(arms("╯").unwrap() | arms("│").unwrap()), "┤");

        // Left pane's right edge, then the right pane drawn over it.
        let mut buf = Buffer::empty(Rect::new(0, 0, 1, 4));
        for (y, s) in ["╮", "│", "│", "╯"].into_iter().enumerate() {
            buf[(0, y as u16)].set_symbol(s);
        }
        let wall = SharedWall::column(&buf, 0, 0, 4);
        for (y, s) in ["╭", "│", " ", "╰"].into_iter().enumerate() {
            buf[(0, y as u16)].set_symbol(s);
        }
        wall.join(&mut buf, Some(border(true)));
        let col: Vec<&str> = (0..4).map(|y| buf[(0, y)].symbol()).collect();
        assert_eq!(col, ["┬", "│", "│", "┴"]);
        assert_eq!(buf[(0, 1)].fg, DEFAULT.border_focus);

        // Stacked panes: the lower pane's titled top border replaces the upper pane's bottom.
        let mut buf = Buffer::empty(Rect::new(0, 0, 6, 1));
        for (x, s) in ["╰", "─", "─", "─", "─", "╯"].into_iter().enumerate() {
            buf[(x as u16, 0)].set_symbol(s);
        }
        let wall = SharedWall::row(&buf, 0, 0, 6);
        for (x, s) in ["╭", "─", "T", " ", "─", "╮"].into_iter().enumerate() {
            buf[(x as u16, 0)].set_symbol(s);
        }
        buf[(2, 0)].set_fg(Color::Yellow);
        wall.join(&mut buf, Some(border(false)));
        let row: Vec<&str> = (0..6).map(|x| buf[(x, 0)].symbol()).collect();
        assert_eq!(
            row,
            ["├", "─", "T", " ", "─", "┤"],
            "title padding stays blank"
        );
        assert_eq!(buf[(2, 0)].fg, Color::Yellow, "title text keeps its style");
    }
}
