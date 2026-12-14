//! The decision card: what was decided, in plain words, and the alternatives not taken.

use jiff::Timestamp;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Padding, Paragraph};

use super::card::{wrap, wrap_lines};
use super::glyphs::{ago, clean, fit};
use crate::ids::DId;
use crate::replay::{Decision, Plan};

const DIM: Style = Style::new().fg(Color::DarkGray);
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

fn find(plan: &Plan, d: DId) -> Option<&Decision> {
    plan.decisions.iter().find(|x| x.d == d)
}

/// The card body for `d`, `width` columns wide.
pub fn lines(plan: &Plan, d: DId, now: Timestamp, width: usize) -> Vec<Line<'static>> {
    let Some(x) = find(plan, d) else {
        return vec![Line::styled(
            fit(&format!("{d} is no longer in this plan."), width),
            DIM,
        )];
    };
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut about = Vec::new();
    if let Some(t) = x.task {
        let title = plan
            .tasks
            .get(&t)
            .map_or(String::new(), |k| format!(" \"{}\"", clean(&k.title)));
        about.push(format!("task {t}{title}"));
    }
    about.push(format!("decided {}", ago(x.at, now)));
    for l in wrap("", &about.join(" · "), width) {
        out.push(Line::styled(l, DIM));
    }
    out.push(Line::raw(""));
    for l in wrap_lines(&x.text, width) {
        out.push(Line::styled(l, BOLD));
    }
    if let Some(body) = &x.body {
        out.push(Line::raw(""));
        for l in wrap_lines(body, width) {
            out.push(Line::raw(l));
        }
    }
    if let Some(q) = x.q.and_then(|q| plan.questions.get(&q)) {
        out.push(Line::raw(""));
        out.extend(
            wrap(&format!("Answers {}: ", q.q), &q.text, width)
                .into_iter()
                .map(Line::raw),
        );
    }
    if !x.alts.is_empty() {
        out.push(Line::raw(""));
        out.push(Line::styled("Not chosen", BOLD));
        for a in &x.alts {
            out.extend(wrap("• ", a, width).into_iter().map(Line::raw));
        }
    }
    out
}

pub fn footer(plan: &Plan, d: DId) -> &'static str {
    match task(plan, d) {
        Some(_) => "[enter] task card  [Esc] back  [q] quit",
        None => "[Esc] back  [q] quit",
    }
}

/// The task the decision is about, while that task is still in the plan.
pub fn task(plan: &Plan, d: DId) -> Option<crate::ids::TaskId> {
    find(plan, d)
        .and_then(|x| x.task)
        .filter(|t| plan.task(*t).is_some())
}

fn split(area: Rect) -> (Rect, Rect) {
    let rows = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).split(area);
    (rows[0], rows[1])
}

fn frame() -> Block<'static> {
    Block::bordered().padding(Padding::horizontal(1))
}

/// How far the card can scroll in `area`.
pub fn max_scroll(plan: &Plan, d: DId, now: Timestamp, area: Rect) -> u16 {
    let (body, _) = split(area);
    let inner = frame().inner(body);
    lines(plan, d, now, inner.width as usize)
        .len()
        .saturating_sub(inner.height as usize)
        .min(u16::MAX as usize) as u16
}

pub fn render(f: &mut Frame, area: Rect, plan: &Plan, d: DId, now: Timestamp, scroll: u16) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let (body, footer_row) = split(area);
    let block = frame().title_top(Line::styled(format!(" {d} "), BOLD));
    let inner = block.inner(body);
    f.render_widget(block, body);
    let all = lines(plan, d, now, inner.width as usize);
    let max = all.len().saturating_sub(inner.height as usize);
    let scroll = (scroll as usize).min(max) as u16;
    f.render_widget(Paragraph::new(all).scroll((scroll, 0)), inner);
    f.render_widget(
        Paragraph::new(Line::styled(
            fit(footer(plan, d), footer_row.width as usize),
            DIM,
        )),
        footer_row,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::parse_all;
    use crate::replay::replay;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    const LOG: &str = "# estado log v1\n\
2026-12-10T09:00:00+00:00 NEW_TASK 9 \"World saving\"\n\
2026-12-10T09:30:00+00:00 OPEN_QUESTION Q3 9 \"Compress the saves?\"\n\
2026-12-10T10:00:00+00:00 DECISION D2 Q3 9 \"Compress saves with zstd: loads twice as fast\"\n\
2026-12-10T10:00:00+00:00 DECISION_BODY D2 \"Benchmarked on a 200MB world; zstd cut load time in half.\"\n\
2026-12-10T10:00:00+00:00 DECISION_ALT D2 \"lz4: faster to write, but files are 40% bigger\"\n\
2026-12-10T10:00:00+00:00 DECISION_ALT D2 \"no compression: saves get too big\"\n\
2026-12-10T10:05:00+00:00 DECISION D3 \"Plain one\"\n";

    fn draw(d: u32) -> Vec<String> {
        let board = replay(&parse_all(LOG));
        let now = "2026-12-10T12:00:00Z".parse().unwrap();
        let mut t = Terminal::new(TestBackend::new(70, 16)).unwrap();
        t.draw(|f| render(f, f.area(), board.current(), DId(d), now, 0))
            .unwrap();
        super::super::project::tests::lines(t.backend().buffer())
    }

    #[test]
    fn card_shows_the_decision_and_what_was_not_chosen() {
        let l = draw(2);
        let text = l.join("\n");
        assert!(l[0].starts_with("┌ D2 "), "{text}");
        for want in [
            "task 9 \"World saving\" · decided 2h ago",
            "Compress saves with zstd: loads twice as fast",
            "Benchmarked on a 200MB world; zstd cut load time in half.",
            "Answers Q3: Compress the saves?",
            "Not chosen",
            "• lz4: faster to write, but files are 40% bigger",
            "• no compression: saves get too big",
        ] {
            assert!(text.contains(want), "{want}: {text}");
        }
        assert_eq!(l.last().unwrap(), "[enter] task card  [Esc] back  [q] quit");
    }

    #[test]
    fn a_plain_decision_has_no_task_key() {
        let l = draw(3);
        assert!(!l.join("\n").contains("Not chosen"));
        assert_eq!(l.last().unwrap(), "[Esc] back  [q] quit");
        assert!(draw(9).join("\n").contains("D9 is no longer in this plan."));
    }
}
