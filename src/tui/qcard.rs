//! The question card: one question with the agent's pick, how sure it is, the options and
//! why it asks, and the replies the user can send from here (the agent confirms in chat).

use jiff::Timestamp;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Padding, Paragraph};

use super::card::{wrap, wrap_lines};
use super::colors::{priority_style, sure_style};
use super::glyphs::{self, ago, clean, fit};
use crate::cli::RecallHow;
use crate::event::ReplyKind;
use crate::ids::QId;
use crate::replay::{Plan, QState, Question};

const DIM: Style = Style::new().fg(Color::DarkGray);
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

/// One choice on the card's reply menu: its shortcut key, its label, what it sends.
pub struct Item {
    pub key: String,
    pub label: String,
    pub how: Option<RecallHow>,
    pub n: Option<u8>,
}

/// The reply menu for an open question: each option, then accept and reject the pick (when
/// there is one), then ask again.
pub fn menu(x: &Question) -> Vec<Item> {
    let pick = x.pick.as_ref().map(|(_, p)| p.as_str());
    let mut items: Vec<Item> = x
        .options
        .iter()
        .enumerate()
        .map(|(i, o)| Item {
            key: (i + 1).to_string(),
            label: if Some(o.as_str()) == pick {
                format!("{o}  ← my pick")
            } else {
                o.clone()
            },
            how: Some(RecallHow::Option),
            n: Some(i as u8 + 1),
        })
        .collect();
    if let Some(p) = pick {
        items.push(Item {
            key: "y".into(),
            label: format!("Accept my pick: {p}"),
            how: Some(RecallHow::Accept),
            n: None,
        });
        items.push(Item {
            key: "n".into(),
            label: "Reject my pick".into(),
            how: Some(RecallHow::Reject),
            n: None,
        });
    }
    items.push(Item {
        key: "a".into(),
        label: "Ask again in chat".into(),
        how: None,
        n: None,
    });
    items
}

/// Where the menu's highlight starts: on the pick (as an option, else "accept"), else on
/// the first item.
pub fn default_item(x: &Question) -> usize {
    let pick = x.pick.as_ref().map(|(_, p)| p.as_str());
    let items = menu(x);
    x.options
        .iter()
        .position(|o| Some(o.as_str()) == pick)
        .or_else(|| items.iter().position(|i| i.how == Some(RecallHow::Accept)))
        .unwrap_or(0)
}

/// The card body for `q`, `width` columns wide; empty when the plan has no such question.
pub fn lines(plan: &Plan, q: QId, now: Timestamp, width: usize) -> Vec<Line<'static>> {
    body(plan, q, now, width, None).0
}

/// The card body, with the reply menu when `cursor` is set (an open question of the live
/// plan), and the line the highlighted item starts on.
pub fn body(
    plan: &Plan,
    q: QId,
    now: Timestamp,
    width: usize,
    cursor: Option<usize>,
) -> (Vec<Line<'static>>, Option<usize>) {
    let Some(x) = plan.questions.get(&q) else {
        return (
            vec![Line::styled(
                fit(&format!("{q} is no longer in this plan."), width),
                DIM,
            )],
            None,
        );
    };
    let cursor = cursor.filter(|_| x.state == QState::Open);
    let mut at = None;
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut about = vec![format!("asked {}", ago(x.asked, now))];
    if let Some(t) = x.task {
        let title = plan
            .tasks
            .get(&t)
            .map_or(String::new(), |k| format!(" \"{}\"", clean(&k.title)));
        about.insert(0, format!("task {t}{title}"));
    }
    for l in wrap("", &about.join(" · "), width) {
        out.push(Line::styled(l, DIM));
    }
    out.push(Line::raw(""));
    for l in wrap_lines(&x.text, width) {
        out.push(Line::styled(l, BOLD));
    }
    match &x.state {
        QState::Open => {}
        QState::Answered(a) => {
            out.push(Line::raw(""));
            out.extend(wrap("Answered: ", a, width).into_iter().map(Line::raw));
        }
        QState::Retired(a) => {
            out.push(Line::raw(""));
            out.extend(wrap("Retired: ", a, width).into_iter().map(Line::raw));
        }
    }
    if let Some(w) = &x.why {
        out.push(Line::raw(""));
        out.push(Line::styled("Why", BOLD));
        out.extend(wrap_lines(w, width).into_iter().map(Line::raw));
    }
    let pick = x.pick.as_ref().map(|(_, p)| p.as_str());
    if let Some((sure, p)) = &x.pick {
        out.push(Line::raw(""));
        let head = format!("Pick: {p} · ");
        let prev_note = if x.pick_history.len() > 1 {
            let (_, prev_sure, prev_text) = &x.pick_history[x.pick_history.len() - 2];
            if prev_text != p && prev_sure != sure {
                format!(" (revised, was {prev_sure}%)")
            } else if prev_sure != sure {
                format!(" (was {prev_sure}%)")
            } else if prev_text != p {
                " (revised)".to_string()
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        let pct = format!("{sure}% sure");
        if unicode_width::UnicodeWidthStr::width(head.as_str()) + pct.len() + prev_note.len()
            <= width
        {
            let mut spans = vec![Span::raw(head), Span::styled(pct, sure_style(*sure))];
            if !prev_note.is_empty() {
                spans.push(Span::styled(prev_note, DIM));
            }
            out.push(Line::from(spans));
        } else {
            out.extend(wrap("Pick: ", p, width).into_iter().map(Line::raw));
            let mut spans = vec![Span::styled(pct, sure_style(*sure))];
            if !prev_note.is_empty() {
                spans.push(Span::styled(prev_note, DIM));
            }
            out.push(Line::from(spans));
        }
    }
    match cursor {
        Some(c) => {
            // The reply menu: arrows move the highlight, Enter sends it.
            out.push(Line::raw(""));
            out.push(Line::styled("Reply", BOLD));
            let items = menu(x);
            let c = c.min(items.len().saturating_sub(1));
            for (i, it) in items.iter().enumerate() {
                let mark = if i == c { "▸" } else { " " };
                if i == c {
                    at = Some(out.len());
                }
                for l in wrap(&format!("{mark} {:<2} ", it.key), &it.label, width) {
                    out.push(if i == c {
                        Line::styled(
                            format!("{l:<width$}"),
                            Style::new().add_modifier(Modifier::REVERSED),
                        )
                    } else {
                        Line::raw(l)
                    });
                }
            }
        }
        None if !x.options.is_empty() => {
            out.push(Line::raw(""));
            out.push(Line::styled("Options", BOLD));
            for (i, o) in x.options.iter().enumerate() {
                let mark = if Some(o.as_str()) == pick {
                    "  ← pick"
                } else {
                    ""
                };
                for l in wrap(&format!("{} ", i + 1), &format!("{o}{mark}"), width) {
                    out.push(Line::raw(l));
                }
            }
        }
        None => {}
    }
    if x.recall_pending {
        out.push(Line::raw(""));
        let what = match &x.reply {
            None => "asked to put it to you again".to_string(),
            Some((ReplyKind::Accept, p)) => format!("you accepted the pick \"{p}\""),
            Some((ReplyKind::Choose, o)) => format!("you chose option {o}"),
            Some((ReplyKind::Reject, p)) => format!("you rejected the pick \"{p}\""),
            Some((ReplyKind::Text, t)) => format!("you replied \"{t}\""),
        };
        let text = format!("Sent to the agent: {what}. It confirms with you in chat.");
        out.extend(
            wrap(&format!("{} ", glyphs::RECALL), &text, width)
                .into_iter()
                .map(Line::raw),
        );
    }
    (out, at)
}

/// The title row: id and priority on the left, how sure the pick is on the right.
fn title(x: Option<&Question>, q: QId) -> (Line<'static>, Option<Line<'static>>) {
    let Some(x) = x else {
        return (Line::styled(format!(" {q} "), BOLD), None);
    };
    let mut left = vec![Span::styled(format!(" {q}"), BOLD)];
    if let Some(p) = x.priority {
        left.push(Span::raw(" "));
        left.push(Span::styled(format!("P{p}"), priority_style(p)));
    }
    left.push(Span::raw(" "));
    let right = x.pick.as_ref().map(|(sure, _)| {
        Line::styled(
            format!(" {sure}% sure "),
            sure_style(*sure).add_modifier(Modifier::BOLD),
        )
        .right_aligned()
    });
    (Line::from(left), right)
}

/// The keys this card takes for `x`: the reply menu only for an open question of the live
/// plan (each item shows its own shortcut key).
pub fn footer(x: Option<&Question>, live: bool) -> String {
    if x.is_some_and(|x| live && x.state == QState::Open) {
        "[↑/↓] move  [enter] send  [m] msg  [Esc] back  [q] quit".to_string()
    } else {
        "[Esc] back  [q] quit".to_string()
    }
}

fn split(area: Rect) -> (Rect, Rect) {
    let rows = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).split(area);
    (rows[0], rows[1])
}

fn frame() -> Block<'static> {
    Block::bordered().padding(Padding::horizontal(1))
}

/// How far the card can scroll in `area`.
pub fn max_scroll(plan: &Plan, q: QId, now: Timestamp, area: Rect, cursor: Option<usize>) -> u16 {
    let (outer, _) = split(area);
    let inner = frame().inner(outer);
    body(plan, q, now, inner.width as usize, cursor)
        .0
        .len()
        .saturating_sub(inner.height as usize)
        .min(u16::MAX as usize) as u16
}

/// The scroll that keeps the highlighted menu item in view, from `scroll`.
pub fn follow(plan: &Plan, q: QId, now: Timestamp, area: Rect, cursor: usize, scroll: u16) -> u16 {
    let (outer, _) = split(area);
    let inner = frame().inner(outer);
    let h = inner.height as usize;
    let (all, at) = body(plan, q, now, inner.width as usize, Some(cursor));
    let Some(at) = at else { return scroll };
    let s = scroll as usize;
    let new = if at < s {
        at
    } else if h > 0 && at >= s + h {
        at + 1 - h
    } else {
        s
    };
    new.min(all.len().saturating_sub(h)) as u16
}

pub fn render(
    f: &mut Frame,
    area: Rect,
    plan: &Plan,
    q: QId,
    now: Timestamp,
    scroll: u16,
    cursor: Option<usize>,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let live = cursor.is_some();
    let (outer, footer_row) = split(area);
    let x = plan.questions.get(&q);
    let (left, right) = title(x, q);
    let mut block = frame().title_top(left);
    if let Some(r) = right {
        block = block.title_top(r);
    }
    let inner = block.inner(outer);
    f.render_widget(block, outer);
    let (all, _) = body(plan, q, now, inner.width as usize, cursor);
    let max = all.len().saturating_sub(inner.height as usize);
    let scroll = (scroll as usize).min(max) as u16;
    f.render_widget(Paragraph::new(all).scroll((scroll, 0)), inner);
    f.render_widget(
        Paragraph::new(Line::styled(
            fit(&footer(x, live), footer_row.width as usize),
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
2026-12-10T10:00:00+00:00 OPEN_QUESTION Q5 9 \"Keep old saves?\"\n\
2026-12-10T10:00:00+00:00 QUESTION_PICK Q5 90% \"migrate on load\"\n\
2026-12-10T10:00:00+00:00 QUESTION_OPTION Q5 \"migrate on load\"\n\
2026-12-10T10:00:00+00:00 QUESTION_OPTION Q5 \"drop them\"\n\
2026-12-10T10:00:00+00:00 QUESTION_WHY Q5 \"format v2 changes chunk headers\"\n\
2026-12-10T10:00:00+00:00 QUESTION_PRIORITY Q5 P1\n\
2026-12-10T10:00:00+00:00 OPEN_QUESTION Q6 \"Plain one?\"\n";

    fn now() -> Timestamp {
        "2026-12-10T10:03:00Z".parse().unwrap()
    }

    fn draw(log: &str, q: u32, live: bool) -> (Vec<String>, ratatui::buffer::Buffer) {
        let board = replay(&parse_all(log));
        let mut t = Terminal::new(TestBackend::new(80, 20)).unwrap();
        let x = board.current().questions.get(&QId(q));
        let cursor = x.filter(|_| live).map(default_item);
        t.draw(|f| render(f, f.area(), board.current(), QId(q), now(), 0, cursor))
            .unwrap();
        let buf = t.backend().buffer().clone();
        (super::super::project::tests::lines(&buf), buf)
    }

    #[test]
    fn card_shows_pick_options_why_and_the_keys() {
        let (l, buf) = draw(LOG, 5, true);
        assert!(
            l[0].starts_with("┌ Q5 P1 ") && l[0].ends_with(" 90% sure ┐"),
            "{l:#?}"
        );
        let has = |s: &str| l.iter().any(|x| x.contains(s));
        assert!(has("task 9 \"World saving\" · asked 3m ago"), "{l:#?}");
        assert!(
            has("Keep old saves?") && has("format v2 changes chunk headers"),
            "{l:#?}"
        );
        assert!(has("Pick: migrate on load · 90% sure"), "{l:#?}");
        // The reply menu, highlight on the pick.
        assert!(has("▸ 1  migrate on load  ← my pick"), "{l:#?}");
        assert!(has("  2  drop them"), "{l:#?}");
        assert!(has("  y  Accept my pick: migrate on load"), "{l:#?}");
        assert!(
            has("  n  Reject my pick") && has("  a  Ask again in chat"),
            "{l:#?}"
        );
        let row = l.iter().position(|s| s.contains("▸ 1")).unwrap();
        assert!(buf[(3, row as u16)].modifier.contains(Modifier::REVERSED));
        assert_eq!(
            l.last().unwrap(),
            "[↑/↓] move  [enter] send  [m] msg  [Esc] back  [q] quit"
        );
        let x = unicode_width::UnicodeWidthStr::width(&l[0][..l[0].find("P1").unwrap()]);
        assert_eq!(buf[(x as u16, 0)].fg, Color::Yellow);
    }

    #[test]
    fn plain_old_or_past_questions_offer_fewer_keys() {
        let (l, _) = draw(LOG, 6, true);
        assert!(
            l.iter().any(|s| s.contains("▸ a  Ask again in chat")),
            "{l:#?}"
        );
        assert!(
            l[0].starts_with("┌ Q6 ") && !l[0].contains("sure"),
            "{l:#?}"
        );
        // Read only: the options as a plain list, no menu.
        let (l, _) = draw(LOG, 5, false);
        assert_eq!(l.last().unwrap(), "[Esc] back  [q] quit");
        assert!(
            l.iter().any(|s| s.contains("1 migrate on load  ← pick")),
            "{l:#?}"
        );
        assert!(!l.iter().any(|s| s.contains("Reply")), "{l:#?}");
        let (l, _) = draw(LOG, 9, true);
        assert!(
            l.iter()
                .any(|x| x.contains("Q9 is no longer in this plan.")),
            "{l:#?}"
        );
    }

    #[test]
    fn a_reply_waiting_for_the_agent_says_so() {
        let log = format!(
            "{LOG}2026-12-10T10:01:00+00:00 QUESTION_RECALLED Q5 option \"2. drop them\"\n"
        );
        let (l, _) = draw(&log, 5, true);
        let text = l.join("\n");
        assert!(
            text.contains("Sent to the agent: you chose option 2. drop them."),
            "{text}"
        );
        assert!(text.contains("It confirms with you in"), "{text}");
    }
}
