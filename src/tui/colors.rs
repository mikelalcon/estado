//! Colors by event kind, shared by the timeline and the recent events panel. They match the
//! task card's state colors where the two overlap.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

use crate::event::Event;

/// The color for an event of this kind; `None` keeps the terminal's default.
pub fn event_color(ev: &Event) -> Option<Color> {
    use Event::*;
    Some(match ev {
        NewTask { .. }
        | Rename { .. }
        | Described { .. }
        | Context { .. }
        | TaskPriority { .. }
        | About { .. }
        | ProjectName { .. } => {
            return None;
        }
        Start { .. } | Progress { .. } | Resume { .. } | Expect { .. } => Color::Cyan,
        Done { .. } => Color::Green,
        Stall { .. } => Color::Yellow,
        Fail { .. } => Color::Red,
        Cancel { .. } | Delete { .. } | Clean { .. } => Color::DarkGray,
        Ask { .. }
        | Answer { .. }
        | Retire { .. }
        | Recalled { .. }
        | Delivered { .. }
        | Pick { .. }
        | QOption { .. }
        | Why { .. }
        | Priority { .. } => Color::Magenta,
        Decide { .. } | DecisionAlt { .. } | DecisionBody { .. } => Color::LightMagenta,
        Message { .. } | MessageDelivered { .. } | MessageReply { .. } => Color::LightCyan,
        AgentJoin { .. } | AgentMaster { .. } | TaskClaim { .. } | TaskOffer { .. } => {
            Color::LightGreen
        }
        ResourceLock { .. } => Color::Yellow,
        AgentLeave { .. } | TaskRelease { .. } | ResourceUnlock { .. } => Color::DarkGray,
        Committed { .. } | NoCommit { .. } | Pushed { .. } | Pr { .. } => Color::LightBlue,
        Session { .. }
        | DetailOn { .. }
        | DetailOff { .. }
        | BackfillStart { .. }
        | BackfillEnd { .. } => Color::DarkGray,
    })
}

/// `text` as one line whose first parts get their own style: each `(bytes, style)` takes
/// the next `bytes` of the text, the remainder gets `rest`. A part cut short by `fit` simply
/// ends early.
pub fn styled(text: String, parts: &[(usize, Style)], rest: Style) -> Line<'static> {
    let mut spans = Vec::new();
    let mut at = 0;
    for &(len, style) in parts {
        let mut end = (at + len).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if end > at {
            spans.push(Span::styled(text[at..end].to_string(), style));
        }
        at = end;
    }
    if at < text.len() {
        spans.push(Span::styled(text[at..].to_string(), rest));
    }
    Line::from(spans)
}

/// A question's priority: P0 red and bold, P1 yellow, P2 the default, P3 dim.
pub fn priority_style(p: u8) -> Style {
    match p {
        0 => Style::new()
            .fg(Color::Red)
            .add_modifier(ratatui::style::Modifier::BOLD),
        1 => Style::new().fg(Color::Yellow),
        2 => Style::new(),
        _ => Style::new().fg(Color::DarkGray),
    }
}

/// Terminal color for a persisted agent color token (`sky`, `emerald`, `amber`, ...).
pub fn agent_color(name: &str) -> Color {
    match name {
        "sky" => Color::LightBlue,
        "emerald" => Color::Green,
        "amber" => Color::Yellow,
        "violet" => Color::Magenta,
        "rose" => Color::LightRed,
        "cyan" => Color::Cyan,
        "orange" => Color::LightYellow,
        "lime" => Color::LightGreen,
        _ => Color::Cyan,
    }
}

/// How sure the agent is of its pick: green from 80%, yellow from 50%, red below.
pub fn sure_style(sure: u8) -> Style {
    Style::new().fg(match sure {
        80.. => Color::Green,
        50.. => Color::Yellow,
        _ => Color::Red,
    })
}
