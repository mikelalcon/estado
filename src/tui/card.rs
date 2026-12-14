//! The task card: everything the log knows about one task, on one scrollable screen.

use jiff::ZonedDateTime;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Padding, Paragraph};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::glyphs::{self, clean, fit};
use crate::event::{Event, Stall};
use crate::ids::{QId, TaskId};
use crate::replay::{Plan, QState, Status, TimelineItem};
pub(crate) use crate::summary::{event_question, event_task, phrase};

const DIM: Style = Style::new().fg(Color::DarkGray);
const AMBER: Color = Color::Yellow;
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

fn status_name(s: Status) -> &'static str {
    match s {
        Status::Defined => "DEFINED",
        Status::InProgress => "IN PROGRESS",
        Status::Stalled => "STALLED",
        Status::Done => "DONE",
        Status::Failed => "FAILED",
        Status::Cancelled => "CANCELLED",
    }
}

/// `HH:MM` for today, `MM-DD HH:MM` for another day, in `now`'s zone.
fn when(at: jiff::Timestamp, now: &ZonedDateTime) -> String {
    let z = at.to_zoned_datetime(now.time_zone().clone());
    if z.date() == now.date() {
        z.strftime("%H:%M").to_string()
    } else {
        z.strftime("%m-%d %H:%M").to_string()
    }
}

fn span(secs: i64) -> String {
    let secs = secs.max(0);
    match secs {
        s if s < 60 => "<1m".into(),
        s if s < 3600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h {}m", s / 3600, s % 3600 / 60),
        s => format!("{}d {}h", s / 86_400, s % 86_400 / 3600),
    }
}

/// Word-wrap `text` after `prefix`; continuation lines are indented under the text.
/// Runs of spaces inside a row are kept as written. No row is wider than `width` cells.
pub(crate) fn wrap(prefix: &str, text: &str, width: usize) -> Vec<String> {
    let prefix = clean(prefix);
    let indent = if prefix.width() + 1 < width {
        prefix.width()
    } else {
        0
    };
    let prefix = if indent == 0 { String::new() } else { prefix };
    let avail = width.saturating_sub(indent).max(1);
    let mut tokens: Vec<(bool, String)> = Vec::new();
    for c in clean(text).chars() {
        let sp = c.is_whitespace();
        match tokens.last_mut() {
            Some((s, t)) if *s == sp => t.push(c),
            _ => tokens.push((sp, c.to_string())),
        }
    }
    let mut rows: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut used = 0;
    let mut pending = String::new();
    for (sp, tok) in tokens {
        if sp {
            pending = tok;
            continue;
        }
        let (pw, w) = (pending.width(), tok.width());
        if used > 0 && used + pw + w <= avail {
            cur.push_str(&pending);
            cur.push_str(&tok);
            used += pw + w;
            pending.clear();
            continue;
        }
        if used > 0 {
            rows.push(std::mem::take(&mut cur));
            used = 0;
        } else if rows.is_empty() && pw > 0 && pw + w <= avail {
            // Leading spaces of the whole text stay.
            cur.push_str(&pending);
            used = pw;
        }
        pending.clear();
        // A word wider than a row is cut across rows.
        for c in tok.chars() {
            let cw = c.width().unwrap_or(0);
            if used + cw > avail && used > 0 {
                rows.push(std::mem::take(&mut cur));
                used = 0;
            }
            cur.push(c);
            used += cw;
        }
    }
    rows.push(cur);
    rows.into_iter()
        .enumerate()
        .map(|(i, r)| {
            let lead = if i == 0 {
                prefix.clone()
            } else {
                " ".repeat(indent)
            };
            fit(&format!("{lead}{r}"), width)
        })
        .collect()
}

/// Wrap multi-line text: each line gets its own rows; a blank line is one empty row.
pub(crate) fn wrap_lines(text: &str, width: usize) -> Vec<String> {
    let mut rows = Vec::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            rows.push(String::new());
        } else {
            rows.extend(wrap("", line, width));
        }
    }
    rows
}

fn state_color(s: Status) -> Color {
    match s {
        Status::Done => Color::Green,
        Status::InProgress => Color::Cyan,
        Status::Stalled => AMBER,
        Status::Failed => Color::Red,
        Status::Defined | Status::Cancelled => Color::DarkGray,
    }
}

/// What the task's own events say about its time.
struct Timing {
    work: i64,
    wait: i64,
    /// The phase the task is in now (true = working) and since when.
    open: Option<(bool, i64)>,
    current: Option<(bool, i64)>,
    started: Option<i64>,
    finished: Option<i64>,
}

fn timing(items: &[(&TimelineItem, &Event)], id: TaskId, now: i64) -> Timing {
    let mut t = Timing {
        work: 0,
        wait: 0,
        open: None,
        current: None,
        started: None,
        finished: None,
    };
    fn close(t: &mut Timing, at: i64) {
        if let Some((working, since)) = t.open.take() {
            let d = (at - since).max(0);
            if working {
                t.work += d;
            } else {
                t.wait += d;
            }
        }
    }
    for (it, e) in items {
        let (Some(at), true) = (it.at, event_task(e) == Some(id)) else {
            continue;
        };
        let at = at.as_second();
        match e {
            Event::Start { .. } | Event::Resume { .. } | Event::Progress { .. } => {
                if !matches!(t.open, Some((true, _))) {
                    close(&mut t, at);
                    t.open = Some((true, at));
                    t.started.get_or_insert(at);
                    t.finished = None;
                }
            }
            Event::Stall { .. } => {
                close(&mut t, at);
                t.open = Some((false, at));
                t.finished = None;
            }
            Event::Done { .. }
            | Event::Fail { .. }
            | Event::Cancel { .. }
            | Event::Delete { .. } => {
                close(&mut t, at);
                t.finished = Some(at);
            }
            _ => {}
        }
    }
    t.current = t.open;
    close(&mut t, now);
    t
}

/// When the task reached its current terminal state; `None` when it is not terminal.
/// The one source for "when did it finish": the card's own timing.
pub fn finished_at(plan: &Plan, id: TaskId) -> Option<jiff::Timestamp> {
    let task = plan.task(id)?;
    if !matches!(
        task.status,
        Status::Done | Status::Failed | Status::Cancelled
    ) {
        return None;
    }
    let tm = timing(&items_for(plan, id), id, 0);
    jiff::Timestamp::from_second(tm.finished?).ok()
}

fn items_for(plan: &Plan, id: TaskId) -> Vec<(&TimelineItem, &Event)> {
    let own_questions: Vec<QId> = plan
        .questions
        .values()
        .filter(|q| q.task == Some(id))
        .map(|q| q.q)
        .collect();
    plan.timeline
        .iter()
        .filter_map(|it| it.event.as_ref().map(|e| (it, e)))
        .filter(|(_, e)| {
            event_task(e) == Some(id)
                || event_question(e).is_some_and(|q| own_questions.contains(&q))
        })
        .collect()
}

/// The box title: id and title on the left, state on the right. Both are cut to fit the
/// border row of a card `outer` cells wide; the state keeps its glyph when the name cannot
/// stay. The bool says the title was cut (the body then repeats it in full).
fn title_parts(plan: &Plan, id: TaskId, outer: usize) -> (String, String, bool) {
    let room = outer.saturating_sub(2);
    let (title, right) = match plan.task(id) {
        Some(t) => {
            let prio = t.priority.map_or(String::new(), |p| format!("P{p} "));
            (
                format!(" {id} {prio}{} ", clean(&t.title)),
                format!(" {} {} ", glyphs::status(t.status), status_name(t.status)),
            )
        }
        None => (format!(" {id} "), String::new()),
    };
    let glyph_only = right
        .split_whitespace()
        .next()
        .map_or(String::new(), |g| format!(" {g} "));
    let right = [right, glyph_only]
        .into_iter()
        .find(|r| r.width() + 6 <= room)
        .unwrap_or_default();
    let left_room = room.saturating_sub(right.width());
    let cut = title.width() > left_room;
    (fit(&title, left_room), right, cut)
}

fn heading(name: &str, width: usize) -> Vec<Line<'static>> {
    wrap("", name, width)
        .into_iter()
        .map(|l| Line::styled(l, BOLD))
        .collect()
}

fn pad_bar(work: i64, wait: i64, bw: usize) -> (usize, usize) {
    let total = work + wait;
    if total <= 0 || bw == 0 {
        return (0, 0);
    }
    let mut w = ((bw as i64 * work * 2 + total) / (2 * total)) as usize;
    if work > 0 && wait > 0 && bw >= 2 {
        w = w.clamp(1, bw - 1);
    }
    (w.min(bw), bw - w.min(bw))
}

/// The whole card body (inside the box), wrapped to `width` columns. Never panics; no line
/// is wider than `width`.
pub fn lines(plan: &Plan, id: TaskId, now: ZonedDateTime, width: usize) -> Vec<Line<'static>> {
    lines_with(plan, id, now, width, false)
}

/// Like `lines`; `on_remote` is the viewer's git check that the task's commit is on a
/// remote branch, so the card and the project row agree on the 🌐 marker.
pub fn lines_with(
    plan: &Plan,
    id: TaskId,
    now: ZonedDateTime,
    width: usize,
    on_remote: bool,
) -> Vec<Line<'static>> {
    lines_with_owner_color(plan, id, now, width, on_remote, None)
}

pub fn lines_with_owner_color(
    plan: &Plan,
    id: TaskId,
    now: ZonedDateTime,
    width: usize,
    on_remote: bool,
    owner_color: Option<Color>,
) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let Some(task) = plan.task(id) else {
        for l in wrap("", &format!("Task {id} is no longer in this plan"), width) {
            out.push(Line::styled(l, DIM));
        }
        return out;
    };
    let color = state_color(task.status);
    let now_s = now.timestamp().as_second();
    let items = items_for(plan, id);
    let tm = timing(&items, id, now_s);
    let t_at = |s: i64| when(jiff::Timestamp::from_second(s).unwrap_or_default(), &now);
    let mut sections: Vec<Vec<Line<'static>>> = Vec::new();

    let mut sec: Vec<Line<'static>> = Vec::new();
    let (_, _, cut) = title_parts(plan, id, width + 4);
    if cut {
        for l in wrap("", &format!("{id} {}", task.title), width) {
            sec.push(Line::styled(l, BOLD));
        }
    }
    if let Some(p) = plan.pct(id) {
        let bw = width.saturating_sub(5).min(20);
        let text = if bw == 0 {
            format!("{p}%")
        } else {
            format!("{} {p}%", glyphs::bar(p as usize, 100, bw as u16))
        };
        sec.push(Line::styled(fit(&text, width), Style::new().fg(color)));
    }
    // The status sentence.
    let since = |s: i64| format!("{} ({})", t_at(s), span(now_s - s));
    let sentence = match task.status {
        Status::Defined => "Not started".to_string(),
        Status::InProgress => match tm.current {
            Some((true, s)) => format!("Working since {}", since(s)),
            _ => "Working".into(),
        },
        Status::Stalled => {
            let s = tm.current.filter(|(w, _)| !w).map(|(_, s)| s);
            match (&task.stall, s) {
                (Some(Stall::Question(q)), _) if plan.ready_to_resume(id) => {
                    let what = match plan.questions.get(q).map(|q| &q.state) {
                        Some(QState::Retired(_)) => "retired",
                        _ => "answered",
                    };
                    format!("Ready to resume: {q} {what}")
                }
                (Some(Stall::Question(q)), Some(s)) => {
                    format!("Waiting on {q} since {}", since(s))
                }
                (Some(Stall::Question(q)), None) => format!("Waiting on {q}"),
                (Some(Stall::Text(r)), Some(s)) => format!("Waiting since {}: {r}", since(s)),
                (Some(Stall::Text(r)), None) => format!("Waiting: {r}"),
                (None, Some(s)) => format!("Waiting since {}", since(s)),
                (None, None) => "Waiting".into(),
            }
        }
        Status::Done | Status::Failed | Status::Cancelled => {
            let at = tm
                .finished
                .map_or(String::new(), |f| format!(" {}", t_at(f)));
            let age = tm
                .finished
                .and_then(|f| jiff::Timestamp::from_second(f).ok())
                .map(|f| glyphs::ago(f, now.timestamp()));
            let with_age = |s: &str| age.as_ref().map_or(s.to_string(), |a| format!("{s} · {a}"));
            let reason = |pick: fn(&Event) -> Option<&String>| {
                items
                    .iter()
                    .rev()
                    .find_map(|(_, e)| pick(e))
                    .map_or(String::new(), |r| format!(": {r}"))
            };
            match task.status {
                Status::Done => {
                    let after = match (tm.started, tm.finished) {
                        (Some(s), Some(f)) => format!(" after {}", span(f - s)),
                        _ => String::new(),
                    };
                    with_age(&format!("Done{at}{after}"))
                }
                Status::Failed => format!(
                    "{}{}",
                    with_age(&format!("Failed{at}")),
                    reason(|e| match e {
                        Event::Fail { reason, .. } => Some(reason),
                        _ => None,
                    })
                ),
                _ => format!(
                    "{}{}",
                    with_age(&format!("Cancelled{at}")),
                    reason(|e| match e {
                        Event::Cancel { reason, .. } => Some(reason),
                        _ => None,
                    })
                ),
            }
        }
    };
    for l in wrap("", &sentence, width) {
        sec.push(Line::styled(l, BOLD));
    }
    if let Some(owner) = &task.owner {
        let style = Style::new().fg(owner_color.unwrap_or(Color::Cyan));
        for l in wrap("Owner: ", &format!("@{owner}"), width) {
            sec.push(Line::styled(l, style));
        }
    }
    if let Some(offer) = &task.offered_to {
        let note = offer
            .note
            .as_deref()
            .map(|n| format!(" — {n}"))
            .unwrap_or_default();
        for l in wrap(
            "Offered: ",
            &format!("@{} -> @{}{note}", offer.from, offer.to),
            width,
        ) {
            sec.push(Line::styled(l, Style::new().fg(AMBER)));
        }
    }
    sections.push(sec);

    // Time.
    let mut sec: Vec<Line<'static>> = Vec::new();
    const LABEL: &str = "Time   ";
    let totals: Vec<String> = [(tm.work, "working"), (tm.wait, "waiting")]
        .iter()
        .filter(|(s, _)| *s > 0)
        .map(|(s, n)| format!("{} {n}", span(*s)))
        .collect();
    let totals = totals.join(" · ");
    let mut label = LABEL;
    if !totals.is_empty() && width > LABEL.len() + 1 {
        let same_line = LABEL.len() + 20 + 2 + totals.width() <= width;
        let bw = if same_line {
            20
        } else {
            (width - LABEL.len()).min(20)
        };
        let (w, s) = pad_bar(tm.work, tm.wait, bw);
        let mut spans = vec![
            Span::raw(LABEL),
            Span::styled("█".repeat(w), Style::new().fg(Color::Green)),
            Span::styled("▒".repeat(s), Style::new().fg(AMBER)),
        ];
        if same_line {
            spans.push(Span::raw(format!("  {totals}")));
            sec.push(Line::from(spans));
        } else {
            sec.push(Line::from(spans));
            for l in wrap(&" ".repeat(LABEL.len()), &totals, width) {
                sec.push(Line::raw(l));
            }
        }
        label = "       ";
    }
    let mut times = vec![format!("defined {}", when(task.created, &now))];
    if let Some(s) = tm.started {
        times.push(format!("started {}", t_at(s)));
    }
    if let Some(f) = tm.finished {
        times.push(format!("finished {}", t_at(f)));
    }
    for l in wrap(label, &times.join(" · "), width) {
        sec.push(Line::styled(l, DIM));
    }
    sections.push(sec);

    // Description and context (detail mode).
    if let Some(d) = &task.description {
        let mut sec = heading("Description", width);
        sec.extend(wrap_lines(d, width).into_iter().map(Line::raw));
        sections.push(sec);
    }
    if !task.context.is_empty() {
        let mut sec = heading("Context", width);
        for (at, text) in task.context.iter().rev() {
            sec.push(Line::styled(fit(&when(*at, &now), width), DIM));
            sec.extend(wrap_lines(text, width).into_iter().map(Line::raw));
        }
        sections.push(sec);
    }

    // Progress, oldest first.
    let mut sec: Vec<Line<'static>> = Vec::new();
    for (it, e) in &items {
        let Event::Progress { pct, msg, slow, .. } = e else {
            continue;
        };
        let t = it.at.map_or("--:--".to_string(), |t| when(t, &now));
        let prefix = format!("  {t}  {:<4} ", format!("{pct}%"));
        for l in wrap(&prefix, msg, width) {
            sec.push(Line::raw(l));
        }
        if let Some(s) = slow {
            let indent = " ".repeat(prefix.width());
            for l in wrap(&indent, &format!("{} slow: {s}", glyphs::SLOW), width) {
                sec.push(Line::styled(l, Style::new().fg(AMBER)));
            }
        }
    }
    if !sec.is_empty() {
        sec.splice(0..0, heading("Progress", width));
        sections.push(sec);
    }

    // Questions, decisions, delivery.
    let mut sec: Vec<Line<'static>> = Vec::new();
    // Its own questions, plus the one it is stalled on even when that belongs elsewhere.
    let mut qids: Vec<QId> = plan
        .questions
        .values()
        .filter(|q| q.task == Some(id))
        .map(|q| q.q)
        .collect();
    if let Some(Stall::Question(q)) = &task.stall
        && plan.questions.contains_key(q)
        && !qids.contains(q)
    {
        qids.push(*q);
        qids.sort();
    }
    for q in qids.iter().filter_map(|q| plan.questions.get(q)) {
        let (icon, state) = match q.state {
            QState::Open => ("❓", "OPEN"),
            QState::Answered(_) => ("✅", "ANSWERED"),
            QState::Retired(_) => ("🚫", "RETIRED"),
        };
        let recall = if q.recall_pending {
            format!(" {}", glyphs::RECALL)
        } else {
            String::new()
        };
        for l in wrap(&format!("{icon} {} {state}{recall}  ", q.q), &q.text, width) {
            sec.push(Line::raw(l));
        }
        if let QState::Answered(s) | QState::Retired(s) = &q.state {
            for l in wrap("     → ", s, width) {
                sec.push(Line::styled(l, DIM));
            }
        }
    }
    for d in plan
        .decisions
        .iter()
        .filter(|d| d.task == Some(id) || d.q.is_some_and(|q| qids.contains(&q)))
    {
        for l in wrap(&format!("{} {}  ", glyphs::DECISION, d.d), &d.text, width) {
            sec.push(Line::raw(l));
        }
    }
    let mut delivery: Vec<String> = task.commits.iter().map(|c| format!("💾 {c}")).collect();
    if task.commits.is_empty() && task.no_commit {
        let why = items.iter().rev().find_map(|(_, e)| match e {
            Event::NoCommit { reason, .. } => reason.clone(),
            _ => None,
        });
        delivery.push(format!(
            "no commit needed{}",
            why.as_deref().map_or(String::new(), |w| format!(": {w}"))
        ));
    } else if plan.needs_commit(task) {
        delivery.push("❗ not committed".into());
    }
    if let Some(p) = &task.pushed {
        delivery.push(format!("🌐 {p}"));
    } else if on_remote {
        delivery.push("🌐 on a remote branch".into());
    }
    if let Some(pr) = &task.pr {
        delivery.push(format!("🔀 #{}", pr.trim_start_matches('#')));
    }
    if !delivery.is_empty() {
        for l in wrap("", &delivery.join("   "), width) {
            sec.push(Line::raw(l));
        }
    }
    if !sec.is_empty() {
        sections.push(sec);
    }

    // Subtasks (parents only).
    if !id.is_sub() {
        let mut sec: Vec<Line<'static>> = Vec::new();
        for k in plan.children(id.task) {
            let pct = plan.pct(k.id).map_or(String::new(), |p| format!(" {p}%"));
            let text = format!("{} {}  {}{pct}", k.id, k.title, status_name(k.status));
            for l in wrap(&format!("{} ", glyphs::status(k.status)), &text, width) {
                sec.push(Line::raw(l));
            }
        }
        if !sec.is_empty() {
            sec.splice(0..0, heading("Subtasks", width));
            sections.push(sec);
        }
    }

    // History: newest first.
    let mut sec: Vec<Line<'static>> = Vec::new();
    for (it, e) in items.iter().rev() {
        let Some(mut text) = phrase(e) else { continue };
        if it.reconstructed {
            text.push_str(" (reconstructed)");
        }
        let t = it.at.map_or("--:--".to_string(), |t| when(t, &now));
        for l in wrap(&format!("  {t}  "), &text, width) {
            sec.push(Line::raw(l));
        }
    }
    if !sec.is_empty() {
        sec.splice(0..0, heading("History", width));
        sections.push(sec);
    }

    for (i, s) in sections.into_iter().enumerate() {
        if i > 0 {
            out.push(Line::raw(""));
        }
        out.extend(s);
    }
    out
}

const FOOTER: &str = "[j/k] scroll  [m] msg  [Esc/←] back  [q] quit";

/// The box and the footer row under it.
fn split(area: Rect) -> (Rect, Rect) {
    let rows = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).split(area);
    (rows[0], rows[1])
}

fn frame() -> Block<'static> {
    Block::bordered().padding(Padding::horizontal(1))
}

fn inner(body: Rect) -> Rect {
    frame().inner(body)
}

/// How far the card can scroll in `area`.
pub fn max_scroll(
    plan: &Plan,
    id: TaskId,
    now: &ZonedDateTime,
    area: Rect,
    on_remote: bool,
) -> u16 {
    let (body, _) = split(area);
    let inner = inner(body);
    let n = lines_with(plan, id, now.clone(), inner.width as usize, on_remote).len();
    n.saturating_sub(inner.height as usize)
        .min(u16::MAX as usize) as u16
}

pub fn render(
    f: &mut Frame,
    area: Rect,
    plan: &Plan,
    id: TaskId,
    now: &ZonedDateTime,
    scroll: u16,
    on_remote: bool,
) {
    render_with_owner_color(f, area, plan, id, now, scroll, on_remote, None);
}

#[allow(clippy::too_many_arguments)]
pub fn render_with_owner_color(
    f: &mut Frame,
    area: Rect,
    plan: &Plan,
    id: TaskId,
    now: &ZonedDateTime,
    scroll: u16,
    on_remote: bool,
    owner_color: Option<Color>,
) {
    let (body, footer) = split(area);
    let (left, right, _) = title_parts(plan, id, body.width as usize);
    let color = plan
        .task(id)
        .map_or(Color::DarkGray, |t| state_color(t.status));
    let block = frame().title_top(Line::styled(left, BOLD)).title_top(
        Line::styled(right, Style::new().fg(color).add_modifier(Modifier::BOLD)).right_aligned(),
    );
    let inner = block.inner(body);
    f.render_widget(block, body);
    let all = lines_with_owner_color(
        plan,
        id,
        now.clone(),
        inner.width as usize,
        on_remote,
        owner_color,
    );
    let max = all.len().saturating_sub(inner.height as usize);
    let scroll = (scroll as usize).min(max) as u16;
    f.render_widget(Paragraph::new(all).scroll((scroll, 0)), inner);
    f.render_widget(
        Paragraph::new(Line::styled(fit(FOOTER, footer.width as usize), DIM)),
        footer,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::parse_all;
    use crate::replay::replay;

    const LOG: &str = "# estado log v1\n\
2026-12-10T09:00:00+00:00 NEW_TASK 9 \"World saving\"\n\
2026-12-10T10:00:00+00:00 NEW_SUBTASK 9.1 \"Chunk file format\"\n\
2026-12-10T10:00:00+00:00 NEW_SUBTASK 9.2 \"Region index\"\n\
2026-12-10T10:05:00+00:00 SUBTASK_STARTED 9.2\n\
2026-12-10T10:30:00+00:00 SUBTASK_PROGRESS 9.2 20% \"format drafted\"\n\
2026-12-10T10:40:00+00:00 SUBTASK_COMMITTED 9.2 a1b2c3d\n\
2026-12-10T10:45:00+00:00 SUBTASK_PUSHED 9.2 origin/main\n\
2026-12-10T10:46:00+00:00 SUBTASK_PR 9.2 41\n\
2026-12-10T10:50:00+00:00 OPEN_QUESTION Q3 9.2 \"Index regions by name or by coordinates?\"\n\
2026-12-10T10:55:00+00:00 DECISION D2 Q3 9.2 \"zstd: 2x faster load\"\n\
2026-12-10T11:00:00+00:00 SUBTASK_PROGRESS 9.2 40% \"chunk format read back OK\" \"big test world\"\n\
2026-12-10T11:01:00+00:00 SUBTASK_STALLED 9.2 Q3\n";

    fn plan_of(log: &str) -> Plan {
        replay(&parse_all(log)).plans.pop().unwrap()
    }

    fn plan() -> Plan {
        plan_of(LOG)
    }

    fn at(s: &str) -> ZonedDateTime {
        format!("{s}[UTC]").parse().unwrap()
    }

    fn now() -> ZonedDateTime {
        at("2026-12-10T11:07:00+00:00")
    }

    fn text_at(plan: &Plan, id: &str, w: usize, now: ZonedDateTime) -> Vec<String> {
        lines(plan, id.parse().unwrap(), now, w)
            .iter()
            .map(|l| l.to_string())
            .collect()
    }

    #[test]
    fn card_lists_the_question_it_is_stalled_on_and_decisions_through_it() {
        let p = plan_of(
            "# estado log v1\n\
2026-12-10T09:00:00+00:00 NEW_TASK 1 \"A\"\n\
2026-12-10T09:00:00+00:00 NEW_TASK 2 \"B\"\n\
2026-12-10T09:01:00+00:00 OPEN_QUESTION Q1 1 \"Which cache?\"\n\
2026-12-10T09:02:00+00:00 OPEN_QUESTION Q2 \"Ship it?\"\n\
2026-12-10T09:03:00+00:00 SUBTASK_STARTED 2\n\
2026-12-10T09:04:00+00:00 SUBTASK_STALLED 2 Q1\n\
2026-12-10T09:05:00+00:00 DECISION D1 Q1 \"use lru\"\n",
        );
        let all = text(&p, "2", 80).join("\n");
        assert!(all.contains("Q1 OPEN"), "{all}");
        assert!(all.contains("Which cache?"), "{all}");
        assert!(all.contains("use lru"), "{all}");
        assert!(!all.contains("Ship it?"), "{all}");
    }

    #[test]
    fn card_shows_the_remote_marker_the_row_shows() {
        let p = plan_of(
            "# estado log v1\n\
2026-12-10T09:00:00+00:00 NEW_TASK 1 \"A\"\n\
2026-12-10T09:01:00+00:00 SUBTASK_COMMITTED 1 abc1234\n",
        );
        let get = |remote| {
            lines_with(&p, "1".parse().unwrap(), now(), 80, remote)
                .iter()
                .map(|l| l.to_string())
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(!get(false).contains('🌐'));
        assert!(get(true).contains("🌐 on a remote branch"));
    }

    fn text(plan: &Plan, id: &str, w: usize) -> Vec<String> {
        text_at(plan, id, w, now())
    }

    fn sentence(log: &str, id: &str) -> String {
        let p = plan_of(&format!("# estado log v1\n{log}"));
        let l = text(&p, id, 80);
        l.into_iter()
            .find(|s| !s.contains('▓') && !s.is_empty())
            .unwrap()
    }

    const T: &str = "2026-12-10T";

    #[test]
    fn stalled_subtask_card() {
        let l = text(&plan(), "9.2", 80);
        let all = l.join("\n");
        assert_eq!(l[0], format!("{} 40%", glyphs::bar(40, 100, 20)), "{all}");
        assert_eq!(l[1], "Waiting on Q3 since 11:01 (6m)", "{all}");
        assert_eq!(l[2], "", "{all}");
        assert!(l[3].starts_with("Time   █"), "{all}");
        assert_eq!(l[4], "       defined 10:00 · started 10:05", "{all}");
        let p20 = all.find("  10:30  20%  format drafted").expect(&all);
        let p40 = all
            .find("  11:00  40%  chunk format read back OK")
            .expect(&all);
        assert!(p20 < p40);
        assert!(
            all.contains("\n              🐢 slow: big test world\n"),
            "{all}"
        );
        assert!(
            all.contains("❓ Q3 OPEN  Index regions by name or by coordinates?"),
            "{all}"
        );
        assert!(all.contains("📌 D2  zstd: 2x faster load"), "{all}");
        assert!(
            all.contains("💾 a1b2c3d   🌐 origin/main   🔀 #41"),
            "{all}"
        );
        let h = all.find("History").expect(&all);
        let hist = &all[h..];
        assert!(
            hist.find("11:01  stalled, waiting on Q3").unwrap()
                < hist.find("10:05  started").unwrap(),
            "{all}"
        );
        assert!(
            hist.contains("11:00  progress 40%: chunk format read back OK — slow: big test world")
        );
        assert!(hist.contains("10:40  committed a1b2c3d"), "{all}");
        assert!(hist.contains("10:45  pushed to origin/main"), "{all}");
        assert!(hist.contains("10:46  PR #41"), "{all}");
        assert!(hist.contains("10:50  asked Q3: Index regions"), "{all}");
        assert!(
            hist.contains("10:55  decided D2: zstd: 2x faster load"),
            "{all}"
        );
        assert!(!all.contains('…'), "{all}");
    }

    #[test]
    fn status_sentences() {
        let base = format!("{T}09:00:00+00:00 NEW_TASK 1 \"t\"\n");
        let s = |extra: &str| sentence(&format!("{base}{extra}"), "1");
        assert_eq!(s(""), "Not started");
        assert_eq!(
            s(&format!("{T}10:05:00+00:00 TASK_STARTED 1\n")),
            "Working since 10:05 (1h 2m)"
        );
        assert_eq!(
            s(&format!(
                "{T}10:05:00+00:00 TASK_STARTED 1\n{T}11:01:00+00:00 TASK_STALLED 1 \"disk full\"\n"
            )),
            "Waiting since 11:01 (6m): disk full"
        );
        assert_eq!(
            s(&format!(
                "{T}10:05:00+00:00 TASK_STARTED 1\n{T}10:50:00+00:00 OPEN_QUESTION Q3 1 \"q?\"\n{T}11:01:00+00:00 TASK_STALLED 1 Q3\n{T}11:03:00+00:00 QUESTION_ANSWERED Q3 \"yes\"\n"
            )),
            "Ready to resume: Q3 answered"
        );
        assert_eq!(
            s(&format!(
                "{T}10:05:00+00:00 TASK_STARTED 1\n{T}12:00:00+00:00 TASK_DONE 1\n"
            )),
            "Done 12:00 after 1h 55m · now"
        );
        assert_eq!(
            s(&format!(
                "{T}10:05:00+00:00 TASK_STARTED 1\n{T}12:00:00+00:00 TASK_FAILED 1 \"disk died\"\n"
            )),
            "Failed 12:00 · now: disk died"
        );
        assert_eq!(
            s(&format!(
                "{T}10:05:00+00:00 TASK_STARTED 1\n{T}12:00:00+00:00 TASK_CANCELLED 1 \"no longer needed\"\n"
            )),
            "Cancelled 12:00 · now: no longer needed"
        );
    }

    #[test]
    fn terminal_sentences_carry_the_age() {
        let log = format!(
            "# estado log v1\n{T}10:00:00+00:00 NEW_TASK 1 \"a\"\n{T}10:05:00+00:00 TASK_STARTED 1\n{T}12:00:00+00:00 TASK_DONE 1\n\
{T}10:00:00+00:00 NEW_TASK 2 \"b\"\n{T}12:00:00+00:00 TASK_FAILED 2 \"disk died\"\n"
        );
        let p = plan_of(&log);
        let later = at("2026-12-12T12:30:00+00:00");
        let first = |id| {
            text_at(&p, id, 80, later.clone())
                .into_iter()
                .find(|s| !s.is_empty())
                .unwrap()
        };
        assert_eq!(first("1"), "Done 12-10 12:00 after 1h 55m · 2d ago");
        assert_eq!(first("2"), "Failed 12-10 12:00 · 2d ago: disk died");
    }

    #[test]
    fn time_bar_splits_working_and_waiting() {
        let log = format!(
            "# estado log v1\n{T}10:00:00+00:00 NEW_TASK 1 \"t\"\n{T}10:05:00+00:00 TASK_STARTED 1\n{T}10:50:00+00:00 TASK_STALLED 1 \"later\"\n"
        );
        let p = plan_of(&log);
        let l = text_at(&p, "1", 80, at("2026-12-10T11:52:00+00:00"));
        let bar = l.iter().find(|s| s.starts_with("Time")).unwrap();
        assert_eq!(bar.matches('█').count(), 8, "{bar}");
        assert_eq!(bar.matches('▒').count(), 12, "{bar}");
        assert!(bar.ends_with("  45m working · 1h 2m waiting"), "{bar}");
        // Too narrow for one line: totals go under the bar.
        let l = text_at(&p, "1", 40, at("2026-12-10T11:52:00+00:00"));
        let i = l.iter().position(|s| s.starts_with("Time")).unwrap();
        assert!(l[i + 1].contains("45m working"), "{l:#?}");
        // No time at all: no bar.
        let p = plan_of(&format!(
            "# estado log v1\n{T}10:00:00+00:00 NEW_TASK 1 \"t\"\n"
        ));
        let l = text(&p, "1", 80).join("\n");
        assert!(!l.contains("Time   █") && !l.contains('▒'), "{l}");
        assert!(l.contains("defined 10:00"), "{l}");
    }

    #[test]
    fn long_slow_reason_wraps_in_full_under_the_message() {
        let reason = "the big test world takes three minutes to generate every single time we run the whole suite on this machine";
        let log = format!(
            "# estado log v1\n{T}10:00:00+00:00 NEW_TASK 1 \"t\"\n{T}10:30:00+00:00 TASK_PROGRESS 1 20% \"msg\" \"{reason}\"\n"
        );
        let l = text(&plan_of(&log), "1", 50);
        let i = l.iter().position(|s| s.contains("slow:")).unwrap();
        assert!(l[i].starts_with("              🐢 slow: the big"), "{l:#?}");
        let joined: Vec<&str> = l[i..]
            .iter()
            .take_while(|s| !s.is_empty())
            .map(|s| s.trim())
            .collect();
        let joined = joined.join(" ").replacen("🐢 slow: ", "", 1);
        assert_eq!(joined, reason);
        assert!(l.iter().all(|s| !s.contains('…') && s.width() <= 50));
    }

    #[test]
    fn text_is_kept_as_written() {
        let log = format!(
            "# estado log v1\n{T}10:00:00+00:00 NEW_TASK 1 \"t\"\n{T}10:30:00+00:00 TASK_PROGRESS 1 20% \"a  b   c\\td\"\n"
        );
        let l = text(&plan_of(&log), "1", 80).join("\n");
        assert!(l.contains("a  b   c d"), "{l}");
    }

    #[test]
    fn answered_and_retired_questions_show_their_text() {
        let log = format!(
            "# estado log v1\n{T}10:00:00+00:00 NEW_TASK 1 \"t\"\n\
{T}10:01:00+00:00 OPEN_QUESTION Q1 1 \"which?\"\n{T}10:02:00+00:00 OPEN_QUESTION Q2 1 \"whether?\"\n\
{T}10:03:00+00:00 OPEN_QUESTION Q3 1 \"again?\"\n\
{T}10:04:00+00:00 QUESTION_ANSWERED Q1 \"the first one\"\n{T}10:05:00+00:00 QUESTION_RETIRED Q2 \"moot now\"\n\
{T}10:06:00+00:00 QUESTION_RECALLED Q3\n"
        );
        let l = text(&plan_of(&log), "1", 80).join("\n");
        assert!(
            l.contains("✅ Q1 ANSWERED  which?\n     → the first one"),
            "{l}"
        );
        assert!(
            l.contains("🚫 Q2 RETIRED  whether?\n     → moot now"),
            "{l}"
        );
        assert!(l.contains("❓ Q3 OPEN 💬  again?"), "{l}");
        assert!(l.contains("asked Q1: which?") && l.contains("Q1 answered: the first one"));
        assert!(l.contains("Q2 retired: moot now"), "{l}");
        assert!(l.contains("Q3 recalled from the viewer"), "{l}");
    }

    #[test]
    fn history_uses_plain_words_for_every_event_kind() {
        let log = format!(
            "# estado log v1\n{T}10:00:00+00:00 NEW_TASK 1 \"t\"\n\
{T}10:01:00+00:00 UPDATE_TASK 1 \"new title\"\n{T}10:02:00+00:00 TASK_STARTED 1\n\
{T}10:03:00+00:00 TASK_PROGRESS 1 10% \"m\"\n{T}10:04:00+00:00 TASK_STALLED 1 \"why not\"\n\
{T}10:05:00+00:00 TASK_RESUMED 1 \"back\"\n{T}10:06:00+00:00 TASK_NO_COMMIT 1 \"docs only\"\n\
{T}10:07:00+00:00 TASK_DONE 1 \"shipped\"\n"
        );
        let l = text(&plan_of(&log), "1", 80).join("\n");
        for want in [
            "created",
            "renamed to \"new title\"",
            "started",
            "progress 10%: m",
            "stalled: why not",
            "resumed: back",
            "no commit needed: docs only",
            "done: shipped",
        ] {
            assert!(l.contains(&format!("  {want}")), "{want}\n{l}");
        }
        assert!(l.contains("no commit needed: docs only"));
        let failed = format!(
            "# estado log v1\n{T}10:00:00+00:00 NEW_TASK 1 \"t\"\n{T}10:07:00+00:00 TASK_FAILED 1 \"boom\"\n{T}10:08:00+00:00 TASK_CANCELLED 1 \"stop\"\n"
        );
        let l2 = text(&plan_of(&failed), "1", 80).join("\n");
        assert!(
            l2.contains("failed: boom") && l2.contains("cancelled: stop"),
            "{l2}"
        );
        // And the stalled-subtask card too: no raw event name anywhere.
        let all = [l, l2, text(&plan(), "9.2", 80).join("\n")].join("\n");
        for raw in crate::event::EVENT_NAMES {
            assert!(!all.contains(raw), "{raw} in\n{all}");
        }
    }

    #[test]
    fn delivery_variants() {
        let log = format!(
            "# estado log v1\n{T}10:00:00+00:00 NEW_TASK 1 \"t\"\n{T}10:07:00+00:00 TASK_DONE 1\n"
        );
        let l = text(&plan_of(&log), "1", 80).join("\n");
        assert!(l.contains("❗ not committed"), "{l}");
        let log = format!("{log}{T}10:08:00+00:00 TASK_NO_COMMIT 1 \"docs only\"\n");
        let l = text(&plan_of(&log), "1", 80).join("\n");
        assert!(l.contains("no commit needed: docs only"), "{l}");
        assert!(!l.contains("not committed"), "{l}");
    }

    #[test]
    fn parent_lists_subtasks_and_old_times_show_the_date() {
        let l = text(&plan(), "9", 80).join("\n");
        assert!(l.contains("Subtasks"), "{l}");
        assert!(l.contains("⬜ 9.1 Chunk file format  DEFINED"), "{l}");
        assert!(l.contains("⏳ 9.2 Region index  STALLED 40%"), "{l}");
        let next_day = at("2026-12-12T09:00:00+00:00");
        let l = text_at(&plan(), "9.2", 80, next_day).join("\n");
        assert!(l.contains("defined 12-10 10:00"), "{l}");
        assert!(l.contains("12-10 11:01  stalled"), "{l}");
    }

    #[test]
    fn missing_task_and_narrow_widths_never_panic() {
        assert_eq!(text(&plan(), "7", 40).len(), 1);
        let long = "x".repeat(200);
        let log = format!(
            "# estado log v1\n2026-12-10T10:00:00+00:00 NEW_TASK 1 \"{long}\"\n\
2026-12-10T10:01:00+00:00 TASK_PROGRESS 1 5% \"{long}\" \"{long}\"\n\
2026-12-10T10:02:00+00:00 OPEN_QUESTION Q1 1 \"{long} \u{1f4be}\u{1f4be}\"\n\
2026-12-10T10:03:00+00:00 DECISION D1 Q1 1 \"{long}\"\n\
2026-12-10T10:04:00+00:00 TASK_COMMITTED 1 {long}\n\
2026-12-10T10:05:00+00:00 TASK_STALLED 1 \"{long}\"\n"
        );
        let p = replay(&parse_all(&log)).plans.pop().unwrap();
        for w in [0, 1, 2, 3, 5, 30, 80, 300] {
            for id in ["1", "2"] {
                for l in text(&p, id, w) {
                    assert!(l.width() <= w, "w={w}: {l:?}");
                }
            }
        }
        for w in [0, 1, 2, 7, 30] {
            for l in text(&plan(), "9.2", w) {
                assert!(l.width() <= w, "w={w}: {l:?}");
            }
        }
        for w in [5, 30, 80, 300] {
            let l = text(&p, "1", w).join("");
            assert!(!l.contains('…'), "w={w}");
        }
    }

    #[test]
    fn card_shows_description_and_context_newest_first_without_cuts() {
        let log = "# estado log v1\n2026-12-10T10:00:00+00:00 NEW_TASK 1 \"A\"\n\
2026-12-10T10:01:00+00:00 TASK_DESCRIBED 1 \"first line is quite long indeed\\n\\nthird after blank\"\n\
2026-12-10T10:02:00+00:00 TASK_CONTEXT 1 \"older note\"\n\
2026-12-10T10:03:00+00:00 TASK_CONTEXT 1 \"newer note\\nsecond row\"\n";
        let p = plan_of(log);
        for w in [0, 1, 2, 7, 12, 30, 80] {
            let rows = text(&p, "1", w);
            for l in &rows {
                assert!(l.width() <= w, "w={w}: {l:?}");
                assert!(w < 5 || !l.contains('…'), "w={w}: {l:?}");
            }
        }
        let rows = text(&p, "1", 80);
        let all = rows.join("\n");
        let d = all.find("Description").expect(&all);
        let c = all.find("Context").expect(&all);
        assert!(d < c);
        assert!(all.contains("first line is quite long indeed"));
        let a = rows.iter().position(|l| l.contains("first line")).unwrap();
        assert_eq!(rows[a + 1].trim(), "", "{all}");
        assert!(rows[a + 2].contains("third after blank"));
        assert!(all.find("newer note").unwrap() < all.find("older note").unwrap());
        assert!(all.contains("second row"));
        assert!(all.contains("described") && all.contains("context added"));
        // No wrapped-away words at a narrow width.
        let n = text(&p, "1", 12).join(" ");
        assert!(n.contains("indeed") && n.contains("third"), "{n}");
    }

    #[test]
    fn card_without_detail_has_no_description_or_context() {
        let rows = text(&plan(), "9.2", 60).join("\n");
        assert!(!rows.contains("Description") && !rows.contains("Context"));
    }

    #[test]
    fn reconstructed_description_keeps_the_marker() {
        let log = "# estado log v1\n2026-12-10T10:00:00+00:00 NEW_TASK 1 \"A\"\n\
2026-12-10T10:01:00+00:00 BACKFILL_START \"import\"\n\
2026-12-10T10:01:00+00:00 TASK_DESCRIBED 1 \"x\"\n";
        let all = text(&plan_of(log), "1", 80).join("\n");
        assert!(all.contains("described (reconstructed)"), "{all}");
    }

    #[test]
    fn title_row_keeps_state_glyph_when_narrow() {
        let p = plan();
        let (l, r, cut) = title_parts(&p, "9.2".parse().unwrap(), 80);
        assert_eq!(
            (l.as_str(), r.as_str(), cut),
            (" 9.2 Region index ", " ⏳ STALLED ", false)
        );
        let (l, r, cut) = title_parts(&p, "9.2".parse().unwrap(), 18);
        assert_eq!(r, " ⏳ ");
        assert!(cut && l.width() + r.width() <= 16, "{l:?}");
        let (l, r, _) = title_parts(&p, "9.2".parse().unwrap(), 6);
        assert_eq!(r, "");
        assert!(l.width() <= 4);
        // The cut title is repeated in full in the body.
        assert_eq!(text(&p, "9.2", 20)[0], "9.2 Region index");
    }

    #[test]
    fn long_reasons_wrap_in_full_at_a_narrow_width() {
        let r = "the disk filled up while the region index was being written so every later chunk got truncated and the whole build had to be thrown away";
        assert!(r.len() >= 130);
        let rejoin = |l: &[String], from: &str| {
            let i = l.iter().position(|s| s.contains(from)).unwrap();
            l[i..]
                .iter()
                .take_while(|s| !s.is_empty())
                .map(|s| s.trim())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let cases = [
            ("TASK_FAILED 1", format!("\"{r}\""), true),
            ("TASK_DONE 1", format!("\"{r}\""), false),
        ];
        for (ev, arg, head) in cases {
            let log = format!(
                "# estado log v1\n{T}10:00:00+00:00 NEW_TASK 1 \"t\"\n{T}10:05:00+00:00 TASK_STARTED 1\n{T}12:00:00+00:00 {ev} {arg}\n"
            );
            let l = text(&plan_of(&log), "1", 32);
            assert!(
                l.iter().all(|s| !s.contains('…') && s.width() <= 32),
                "{l:#?}"
            );
            if head {
                assert!(rejoin(&l, "Failed").contains(r), "{l:#?}");
            }
            let hist = rejoin(&l, "12:00  ");
            assert!(hist.contains(r), "{l:#?}");
        }
        let log = format!(
            "# estado log v1\n{T}10:00:00+00:00 NEW_TASK 1 \"t\"\n{T}10:05:00+00:00 TASK_STARTED 1\n\
{T}10:10:00+00:00 TASK_STALLED 1 \"w\"\n{T}10:20:00+00:00 TASK_RESUMED 1 \"{r}\"\n\
{T}10:30:00+00:00 TASK_NO_COMMIT 1 \"{r}\"\n"
        );
        let l = text(&plan_of(&log), "1", 32);
        assert!(
            l.iter().all(|s| !s.contains('…') && s.width() <= 32),
            "{l:#?}"
        );
        assert!(rejoin(&l, "10:30  ").contains(r), "{l:#?}");
        assert!(rejoin(&l, "10:20  ").contains(r), "{l:#?}");
        assert!(rejoin(&l, "no commit needed:").contains(r), "{l:#?}");
    }

    #[test]
    fn late_progress_reopens_the_task_like_replay_and_a_done_task_keeps_its_finish_time() {
        let base = format!(
            "# estado log v1\n{T}10:00:00+00:00 NEW_TASK 1 \"t\"\n{T}10:05:00+00:00 TASK_STARTED 1\n\
{T}12:00:00+00:00 TASK_DONE 1\n"
        );
        let l = text(&plan_of(&base), "1", 80).join("\n");
        assert!(
            l.contains("Done 12:00 after 1h 55m") && l.contains("finished 12:00"),
            "{l}"
        );
        // Replay turns a task with a later progress line back to IN_PROGRESS, and the
        // card agrees with that: it is working again, not finished.
        let late = format!("{base}{T}12:30:00+00:00 TASK_PROGRESS 1 100% \"late\"\n");
        let l = text(&plan_of(&late), "1", 80).join("\n");
        assert!(l.contains("Working since 12:30"), "{l}");
        assert!(!l.contains("finished"), "{l}");
    }

    #[test]
    fn title_cut_flag_uses_the_real_box_width() {
        // Box 24 wide: border row has 22 cells; " 1 abcdefghij " (14) + " ⏳ STALLED " (12) > 22.
        let log = format!(
            "# estado log v1\n{T}10:00:00+00:00 NEW_TASK 1 \"abcdefghij\"\n{T}10:01:00+00:00 TASK_STARTED 1\n{T}10:02:00+00:00 TASK_STALLED 1 \"x\"\n"
        );
        let p = plan_of(&log);
        let (_, _, cut) = title_parts(&p, "1".parse().unwrap(), 28);
        assert!(!cut);
        // Inner width 24 means a 28-wide box: no repeated title line.
        assert!(!text(&p, "1", 24)[0].starts_with("1 abcdefghij"));
    }
}
