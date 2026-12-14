//! The project screen: open questions, task tree, delivery markers, decisions, resume command.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use std::time::{Duration, Instant};

use crossterm::event::{
    self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
    Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Clear, Paragraph, Scrollbar, ScrollbarOrientation, ScrollbarState, Wrap,
};
use unicode_width::UnicodeWidthStr;

use super::all::{self, ProjectSummary};
use super::colors::{priority_style, styled, sure_style};
use super::glyphs::{self, ago, fit};
use super::remote::{self, RemoteEvent, RemoteProject, RemoteProjectRef, RemoteWatchers};
use super::{card, dcard, plans, qcard, recent, timeline};
use crate::cli::{Cmd, RecallHow};
use crate::commands;
use crate::event::Stall;
use crate::ids::{DId, EntityId, QId, TaskId};
use crate::presence::Presence;
use crate::replay::{Board, Plan, Status, Task};
use crate::store::{CmdError, Store};
use crate::{clock, git, registry, status};

/// Ages shown on screen are redrawn at least this often.
const AGE_EVERY: Duration = Duration::from_secs(60);
const POLL: Duration = Duration::from_millis(500);
const DELIVERY_EVERY: Duration = Duration::from_secs(10);
const ALL_EVERY: Duration = Duration::from_secs(2);

#[derive(Clone, Default)]
pub struct Delivery {
    pub committed: bool,
    pub on_remote: bool,
    pub pr: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Screen {
    Project,
    Timeline(usize),
    Plans,
    PastPlan(usize),
    All,
    /// The card of one task, opened from the project or a past-plan screen.
    Card(TaskId),
    /// The card of one question, with the replies the user can send from it.
    Question(QId),
    /// The card of one decision: what was decided and what was not chosen.
    Decision(DId),
}

/// What a line of the project screen stands for. Selection is by identity, so it survives
/// a live reload that moves lines around.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Question(QId),
    Task(TaskId),
    Decision(DId),
    /// A recent event, by its index in the plan's timeline.
    Event(usize),
}

/// One screen line and what a click or Enter on it means. The renderer and the hit test
/// both read this list, so they cannot disagree.
pub struct BodyLine {
    pub line: Line<'static>,
    pub target: Option<Target>,
}

impl BodyLine {
    fn plain(line: Line<'static>) -> BodyLine {
        BodyLine { line, target: None }
    }
}

pub enum Start {
    Project(PathBuf),
    All,
    Server(String),
}

pub struct ProjectView<'a> {
    pub name: &'a str,
    pub board: &'a Board,
    pub plan: usize,
    pub delivery: &'a HashMap<TaskId, Delivery>,
    pub git_repo: bool,
    pub now: jiff::Timestamp,
    /// Each window's scroll, by `Pane::index`.
    pub scrolls: [u16; 4],
    /// The window keys act on.
    pub focus: Pane,
    pub home: Option<PathBuf>,
    pub selected: Option<Target>,
    /// One line shown in place of the footer.
    pub notice: Option<&'a str>,
    /// Whether an agent is there to read messages (the live plan only).
    pub presence: Option<Presence>,
    /// Hide done and cancelled tasks (and parents that have nothing pending below them).
    pub pending_only: bool,
    /// How many recent events to list under the tasks; 0 hides the panel.
    pub recent: usize,
}

/// Delivery markers per visible task. A false answer from git is not remembered across
/// calls that clear it; the caller decides when to `retain` only the true entries.
pub fn delivery_for(
    plan: &Plan,
    dir: &Path,
    cache: &mut HashMap<String, bool>,
) -> HashMap<TaskId, Delivery> {
    let mut out = HashMap::new();
    for t in plan.visible_tasks() {
        let on_remote = t.pushed.is_some()
            || t.commits.iter().any(|sha| {
                *cache
                    .entry(sha.clone())
                    .or_insert_with(|| git::remote_contains(dir, sha))
            });
        out.insert(
            t.id,
            Delivery {
                committed: !t.commits.is_empty(),
                on_remote,
                pr: t.pr.clone(),
            },
        );
    }
    out
}

const HEAD: Style = Style::new().add_modifier(Modifier::BOLD);
const DIM: Style = Style::new().fg(Color::DarkGray);

/// `left` padded so `right` sits at the right edge. The left text keeps at least 40% of the
/// width; a longer right text is cut with `…` instead of dropped.
fn row(left: &str, right: &str, width: usize, style: Style) -> Line<'static> {
    let right_max = width.saturating_sub(width * 40 / 100 + 1);
    let right = if right.is_empty() || right_max == 0 {
        String::new()
    } else {
        fit(right, right_max)
    };
    let left = if right.is_empty() {
        fit(left, width)
    } else {
        fit(left, width - right.width() - 1)
    };
    let pad = width.saturating_sub(left.width() + right.width());
    let mut spans = vec![Span::styled(left, style)];
    if !right.is_empty() {
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled(right, DIM));
    }
    Line::from(spans)
}

fn task_right(plan: &Plan, t: &Task, v: &ProjectView, with_age: bool, with_owner: bool) -> String {
    let mut parts: Vec<String> = Vec::new();
    if with_owner {
        if let Some(owner) = &t.owner {
            parts.push(format!("@{owner}"));
        }
        if let Some(offer) = &t.offered_to {
            parts.push(format!("->@{}", offer.to));
        }
    }
    if t.status == Status::InProgress
        && let Some(p) = plan.pct(t.id)
    {
        parts.push(format!("{p}%"));
    }
    let d = v.delivery.get(&t.id).cloned().unwrap_or_default();
    if d.committed {
        parts.push("💾".into());
    }
    if d.on_remote {
        parts.push("🌐".into());
    }
    if let Some(pr) = &d.pr {
        parts.push(format!("🔀#{pr}"));
    }
    if v.git_repo && plan.needs_commit(t) {
        parts.push("uncommitted".into());
    }
    if t.status == Status::Stalled {
        match &t.stall {
            Some(Stall::Question(q)) if plan.ready_to_resume(t.id) => {
                parts.push(format!("ready to resume ({q} ✓)"));
            }
            Some(Stall::Question(q)) => parts.push(format!("waiting on {q}")),
            Some(Stall::Text(r)) => parts.push(r.clone()),
            None => {}
        }
    }
    if with_age && let Some(f) = card::finished_at(plan, t.id) {
        parts.push(ago(f, v.now));
    }
    parts.join(" ")
}

/// True when the view shows a plan that is not the board's current one.
fn is_past(v: &ProjectView) -> bool {
    v.plan + 1 < v.board.plans.len()
}

/// Ages on screen move once a minute: a redraw is due when `AGE_EVERY` passed since the last.
fn redraw_due(last: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last) >= AGE_EVERY
}

/// True when the all projects screen is due a refresh: at least `ALL_EVERY` since the last.
fn all_due(last: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last) >= ALL_EVERY
}

/// True when the log should be re-read: at least `POLL` since the last check.
fn poll_due(last: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last) >= POLL
}

/// The project screen's windows, top to bottom.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pane {
    Questions,
    Tasks,
    Decisions,
    Recent,
}

impl Pane {
    pub const ALL: [Pane; 4] = [Pane::Questions, Pane::Tasks, Pane::Decisions, Pane::Recent];

    pub fn index(self) -> usize {
        self as usize
    }

    /// The window a target lives in.
    fn of(t: Target) -> Pane {
        match t {
            Target::Question(_) => Pane::Questions,
            Target::Task(_) => Pane::Tasks,
            Target::Decision(_) => Pane::Decisions,
            Target::Event(_) => Pane::Recent,
        }
    }
}

/// One row per open question.
fn question_lines(v: &ProjectView, width: usize) -> Vec<BodyLine> {
    let Some(plan) = v.board.plans.get(v.plan) else {
        return Vec::new();
    };
    let past = is_past(v);
    plan.open_questions()
        .iter()
        .map(|q| {
            let sure = q.pick.as_ref().map(|(s, _)| format!("{s}%"));
            let mut right: Vec<String> = sure.iter().cloned().collect();
            right.extend(q.task.map(|t| format!("task {t}")));
            right.push(ago(q.asked, v.now));
            let mark = if q.recall_pending && !past {
                format!(" {}", glyphs::RECALL)
            } else {
                String::new()
            };
            let prio = q.priority.map_or(String::new(), |p| format!("P{p} "));
            let main = format!("{}{mark}  {}", q.q, q.text);
            let pick = q
                .pick
                .as_ref()
                .map_or(String::new(), |(_, p)| format!(" → {p}"));
            let mut line = row(
                &format!("{prio}{main}{pick}"),
                &right.join(" · "),
                width,
                Style::new(),
            );
            // Priority in its color, the pick dim, the percentage in its color.
            let left = line.spans.remove(0).content.into_owned();
            let prio_style = q.priority.map_or(Style::new(), priority_style);
            let mut spans = styled(
                left,
                &[(prio.len(), prio_style), (main.len(), Style::new())],
                DIM,
            )
            .spans;
            // What is left is the padding and the right text, when there is room for it.
            if let Some((s, _)) = &q.pick
                && line.spans.len() >= 2
                && let Some(r) = line.spans.pop()
            {
                let pct = sure.as_ref().map_or(0, |p| p.len());
                let right = styled(r.content.into_owned(), &[(pct, sure_style(*s))], DIM);
                line.spans.extend(right.spans);
            }
            spans.extend(line.spans);
            BodyLine {
                line: Line::from(spans),
                target: Some(Target::Question(q.q)),
            }
        })
        .collect()
}

fn id_width<'a>(ids: impl Iterator<Item = &'a Task>) -> usize {
    ids.map(|t| t.id.to_string().width()).max().unwrap_or(0)
}

/// The task tree, and how many tasks the pending-only filter hides.
fn task_lines(v: &ProjectView, width: usize) -> (Vec<BodyLine>, usize) {
    let Some(plan) = v.board.plans.get(v.plan) else {
        return (Vec::new(), 0);
    };
    let all = plan.visible_tasks();
    let tasks: Vec<&Task> = if v.pending_only {
        let open = |t: &Task| !matches!(t.status, Status::Done | Status::Cancelled);
        all.iter()
            .copied()
            .filter(|t| {
                open(t) || (!t.id.is_sub() && plan.children(t.id.task).into_iter().any(&open))
            })
            .collect()
    } else {
        all.clone()
    };
    let hidden = all.len() - tasks.len();
    if tasks.is_empty() {
        let note = if hidden > 0 {
            "Nothing pending"
        } else {
            "No tasks yet"
        };
        return (vec![BodyLine::plain(Line::styled(note, DIM))], hidden);
    }
    let top_w = id_width(tasks.iter().copied().filter(|t| !t.id.is_sub()));
    let sub_w = id_width(tasks.iter().copied().filter(|t| t.id.is_sub()));
    let mut out = Vec::new();
    for t in tasks {
        let (indent, idw) = if t.id.is_sub() {
            ("  ", sub_w)
        } else {
            ("", top_w)
        };
        let prio = t.priority.map_or(String::new(), |p| format!("P{p} "));
        let prefix = format!(
            "{indent}{} {:<idw$} ",
            glyphs::status(t.status),
            t.id.to_string()
        );
        let left = format!("{prefix}{prio}{}", t.title);
        let style = match t.status {
            Status::Done | Status::Cancelled => DIM,
            _ => Style::new(),
        };
        // The age goes first when the title would be cut for it.
        let show_owner = width >= 70;
        let full = task_right(plan, t, v, true, show_owner);
        let right_max = width.saturating_sub(width * 40 / 100 + 1);
        let fits = |s: &str| s.width() <= right_max && left.width() + 1 + s.width() <= width;
        let right = if fits(&full) {
            full
        } else {
            let no_age = task_right(plan, t, v, false, show_owner);
            if fits(&no_age) || !show_owner {
                no_age
            } else {
                // Drop @owner before cutting the task title on narrow terminals.
                task_right(plan, t, v, false, false)
            }
        };
        let mut line = row(&left, &right, width, style);
        if let Some(owner) = t.owner.as_deref()
            && !matches!(t.status, Status::Done | Status::Cancelled)
            && let Some(info) = v.board.agents.get(owner)
            && let Some(last_span) = line.spans.last_mut()
        {
            let tag = format!("@{owner}");
            if last_span.content.contains(&tag) {
                let text = last_span.content.as_ref().to_string();
                let base_style = last_span.style;
                if let Some(pos) = text.find(&tag) {
                    let color = super::colors::agent_color(&info.color);
                    let mut rebuilt = Vec::new();
                    if pos > 0 {
                        rebuilt.push(Span::styled(text[..pos].to_string(), base_style));
                    }
                    rebuilt.push(Span::styled(tag.clone(), Style::new().fg(color)));
                    if pos + tag.len() < text.len() {
                        rebuilt.push(Span::styled(
                            text[pos + tag.len()..].to_string(),
                            base_style,
                        ));
                    }
                    line.spans.pop();
                    line.spans.extend(rebuilt);
                }
            }
        }
        if let Some(p) = t.priority
            && !matches!(t.status, Status::Done | Status::Cancelled)
        {
            let first = line.spans.remove(0).content.into_owned();
            let colored = styled(
                first,
                &[(prefix.len(), style), (prio.len(), priority_style(p))],
                style,
            );
            line.spans.splice(0..0, colored.spans);
        }
        out.push(BodyLine {
            line,
            target: Some(Target::Task(t.id)),
        });
    }
    (out, hidden)
}

/// Every decision, newest first.
fn decision_lines(v: &ProjectView, width: usize) -> Vec<BodyLine> {
    let Some(plan) = v.board.plans.get(v.plan) else {
        return Vec::new();
    };
    plan.decisions
        .iter()
        .rev()
        .map(|d| {
            let task = d.task.map(|t| format!("task {t} · ")).unwrap_or_default();
            BodyLine {
                line: row(
                    &format!("{}  {}", d.d, d.text),
                    &format!("{task}{}", ago(d.at, v.now)),
                    width,
                    Style::new(),
                ),
                target: Some(Target::Decision(d.d)),
            }
        })
        .collect()
}

/// The live plan's latest events, newest first.
fn recent_lines(v: &ProjectView, width: usize) -> Vec<BodyLine> {
    if v.recent == 0 || is_past(v) {
        return Vec::new();
    }
    let Some(plan) = v.board.plans.get(v.plan) else {
        return Vec::new();
    };
    recent::lines(plan, v.now, v.recent, width)
        .into_iter()
        .map(|(i, line)| BodyLine {
            line,
            target: Some(Target::Event(i)),
        })
        .collect()
}

fn resume_line(v: &ProjectView, width: usize) -> Option<Line<'static>> {
    let s = v.board.plans.get(v.plan)?.sessions.last()?;
    let cmd = status::resume_command(s, v.home.as_deref());
    Some(Line::styled(fit(&format!("▶ resume: {cmd}"), width), HEAD))
}

fn max_lines_scroll(lines: usize, height: u16) -> u16 {
    lines.saturating_sub(height as usize).min(u16::MAX as usize) as u16
}

/// One window of the project screen.
struct Window {
    pane: Pane,
    title: String,
    lines: Vec<BodyLine>,
    /// The box, borders included.
    area: Rect,
    /// Inside the borders.
    inner: Rect,
    /// This window's scroll, clamped.
    scroll: u16,
}

/// Everything the project screen shows, laid out for `area`. Rendering, hit-testing and
/// selection all start here.
struct Parts {
    windows: Vec<Window>,
    resume: Option<Line<'static>>,
    /// The focused window: the view's focus when that window is on screen, else Tasks.
    focus: Pane,
}

impl Parts {
    fn window(&self, pane: Pane) -> Option<&Window> {
        self.windows.iter().find(|w| w.pane == pane)
    }
}

/// A window shorter than this (two border rows and one line) is not shown.
const MIN_BOX: usize = 3;
/// Rows the Tasks window keeps before the other windows may take any.
const MIN_TASKS: usize = 4;

fn parts(v: &ProjectView, area: Rect) -> Parts {
    let w = area.width as usize;
    let h = area.height as usize;
    let resume = resume_line(v, w);
    // The title row, the resume line and the footer are outside the windows.
    let avail = h.saturating_sub(2 + usize::from(resume.is_some()));
    // A border and a space on each side.
    let inner_w = w.saturating_sub(4);
    let (tasks, hidden) = task_lines(v, inner_w);
    let mut content = [
        question_lines(v, inner_w),
        tasks,
        decision_lines(v, inner_w),
        recent_lines(v, inner_w),
    ];
    let q_title = if is_past(v) {
        format!(
            "❓ Questions left open when this plan ended ({})",
            content[0].len()
        )
    } else {
        format!("❓ Open questions ({})", content[0].len())
    };
    let t_title = match (v.pending_only, hidden) {
        (false, _) => "Tasks".to_string(),
        (true, 0) => "Tasks (pending only)".to_string(),
        (true, n) => format!("Tasks (pending only · {n} hidden)"),
    };
    let titles = [
        q_title,
        t_title,
        format!("Decisions ({})", content[2].len()),
        "Recent".to_string(),
    ];
    let want = |n: usize, cap: usize| {
        if n == 0 {
            0
        } else {
            (n + 2).min(cap.max(MIN_BOX))
        }
    };
    let mut hs = [
        want(content[0].len(), h / 4),
        0,
        want(content[2].len(), h / 5),
        want(content[3].len(), h / 4),
    ];
    // Tasks keeps its minimum: Recent gives way first, then Decisions, then Questions.
    for i in [3, 2, 0] {
        let over = (hs.iter().sum::<usize>() + MIN_TASKS).saturating_sub(avail);
        if over == 0 {
            break;
        }
        hs[i] = hs[i].saturating_sub(over);
        if hs[i] < MIN_BOX {
            hs[i] = 0;
        }
    }
    hs[1] = avail.saturating_sub(hs.iter().sum());
    if hs[1] < MIN_BOX {
        hs[1] = 0;
    }
    let mut y = area.y + 1;
    let mut windows = Vec::new();
    for (i, pane) in Pane::ALL.into_iter().enumerate() {
        let lines = std::mem::take(&mut content[i]);
        if hs[i] == 0 {
            continue;
        }
        let r = Rect::new(area.x, y, area.width, hs[i] as u16);
        y += hs[i] as u16;
        let inner = r.inner(Margin::new(2, 1));
        let scroll = v.scrolls[i].min(max_lines_scroll(lines.len(), inner.height));
        windows.push(Window {
            pane,
            title: titles[i].clone(),
            lines,
            area: r,
            inner,
            scroll,
        });
    }
    let focus = if windows.iter().any(|w| w.pane == v.focus) {
        v.focus
    } else {
        Pane::Tasks
    };
    Parts {
        windows,
        resume,
        focus,
    }
}

/// The windows on screen, top to bottom.
fn panes(v: &ProjectView, area: Rect) -> Vec<Pane> {
    parts(v, area).windows.iter().map(|w| w.pane).collect()
}

/// The window that has the focus on screen.
fn focused(v: &ProjectView, area: Rect) -> Pane {
    parts(v, area).focus
}

/// The selectable items of one window, in order.
fn pane_targets(v: &ProjectView, area: Rect, pane: Pane) -> Vec<Target> {
    parts(v, area)
        .window(pane)
        .map(|w| w.lines.iter().filter_map(|l| l.target).collect())
        .unwrap_or_default()
}

/// Lines inside `pane`'s borders, and how far it can scroll; zeros when it is not shown.
fn pane_size(v: &ProjectView, area: Rect, pane: Pane) -> (u16, u16) {
    parts(v, area).window(pane).map_or((0, 0), |w| {
        (
            w.inner.height,
            max_lines_scroll(w.lines.len(), w.inner.height),
        )
    })
}

/// What a left click at terminal cell (`x`, `y`) hits: the window, and the line's target
/// when the click is on one.
fn hit(v: &ProjectView, area: Rect, x: u16, y: u16) -> Option<(Pane, Option<Target>)> {
    let p = parts(v, area);
    let w = p
        .windows
        .iter()
        .find(|w| w.area.contains(ratatui::layout::Position { x, y }))?;
    let inside = w.inner.contains(ratatui::layout::Position { x, y });
    let target = inside
        .then(|| w.lines.get((w.scroll + y - w.inner.y) as usize)?.target)
        .flatten();
    Some((w.pane, target))
}

/// The scroll of `sel`'s window that keeps it visible, when that needs to change.
fn follow_scroll(v: &ProjectView, area: Rect, sel: Target) -> Option<(Pane, u16)> {
    let p = parts(v, area);
    let w = p.window(Pane::of(sel))?;
    let idx = w.lines.iter().position(|l| l.target == Some(sel))?;
    let h = w.inner.height as usize;
    let top = w.scroll as usize;
    let new = if idx < top {
        idx
    } else if h > 0 && idx >= top + h {
        idx + 1 - h
    } else {
        return None;
    };
    Some((w.pane, new as u16))
}

/// The key hints for the bottom row: the richest variant that fits `w`, else the plainest
/// (cut). The last variant of each list is what the footer was before the `h` key, so `[q]`
/// shows at every width where it did then.
fn footer_text(past: bool, pending: bool, w: usize) -> String {
    let (long, short) = if pending {
        ("[h] show all", "[h] all")
    } else {
        ("[h] hide done", "[h] done")
    };
    let mut c: Vec<String> = if past {
        vec![
            format!(
                "[tab] window  [enter] open  [→] details  [Esc] back  [t] timeline  {long}  [q] quit"
            ),
            format!("[tab] window  [enter] open  [Esc] back  [t] timeline  {long}  [q] quit"),
            format!("[enter] open  [Esc] back  [t] timeline  {long}  [q] quit"),
            format!("[enter] open  [Esc] back  [t] timeline  {short}  [q] quit"),
            "[enter] open  [Esc] back  [t] timeline  [q] quit".into(),
        ]
    } else {
        vec![
            format!(
                "[tab] window  [enter] open  [→] details  [m] message  [t] timeline  [p] past plans  [a] all  {long}  [q] quit"
            ),
            format!(
                "[tab] window  [enter] open  [m] msg  [t] timeline  [p] past plans  [a] all  {long}  [q] quit"
            ),
            format!(
                "[enter] open  [m] msg  [t] timeline  [p] past plans  [a] all  {long}  [q] quit"
            ),
            format!("[enter] open  [t] timeline  [p] past plans  [a] all  {long}  [q] quit"),
            format!("[enter] open  [t] timeline  [p] past  [a] all  {long}  [q] quit"),
            format!("[enter] open  [t] timeline  [p] past plans  [a] all  {short}  [q] quit"),
            format!("[enter] open  [t] timeline  [p] past  [a] all  {short}  [q] quit"),
            "[enter] open  [t] timeline  [p] past plans  [a] all  [q] quit".into(),
            "[enter] open  [t] timeline  [p] past  [a] all  [q] quit".into(),
        ]
    };
    // Widest first; stable, so equal widths keep the order above.
    c.sort_by_key(|t| std::cmp::Reverse(t.width()));
    let last = c.last().cloned().unwrap_or_default();
    fit(c.iter().find(|t| t.width() <= w).unwrap_or(&last), w)
}

fn render_window(f: &mut Frame, win: Window, focused: bool, selected: Option<Target>) {
    let (border, border_style, title_style) = if focused {
        (BorderType::Thick, Style::new(), HEAD)
    } else {
        (BorderType::Plain, DIM, Style::new())
    };
    let title = fit(&win.title, (win.area.width as usize).saturating_sub(4));
    let block = Block::bordered()
        .border_type(border)
        .border_style(border_style)
        .title(Line::styled(format!(" {title} "), title_style));
    f.render_widget(block, win.area);
    let n = win.lines.len();
    let lines: Vec<Line> = win
        .lines
        .into_iter()
        .map(|l| {
            if l.target.is_some() && l.target == selected {
                l.line
                    .patch_style(Style::new().add_modifier(Modifier::REVERSED))
            } else {
                l.line
            }
        })
        .collect();
    f.render_widget(Paragraph::new(lines).scroll((win.scroll, 0)), win.inner);
    let h = win.inner.height;
    if n > h as usize {
        let max = max_lines_scroll(n, h) as usize;
        let mut state = ScrollbarState::new(max + 1)
            .position(win.scroll as usize)
            .viewport_content_length(h as usize);
        let bar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(Some(if focused { "┃" } else { "│" }))
            .thumb_symbol("█")
            .style(border_style);
        f.render_stateful_widget(bar, win.area.inner(Margin::new(0, 1)), &mut state);
    }
}

pub fn render_project(f: &mut Frame, area: Rect, v: &ProjectView) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let w = area.width as usize;
    let Parts {
        windows,
        resume,
        focus,
    } = parts(v, area);

    let (done, total) = v
        .board
        .plans
        .get(v.plan)
        .map(Plan::counts)
        .unwrap_or_default();
    let mut title = if is_past(v) {
        format!("estado · {} · plan {} (read-only)", v.name, v.plan + 1)
    } else {
        format!("estado · {}", v.name)
    };
    if v.board.detail {
        title.push_str(" · detail");
    }
    let right = format!("{} {done}/{total}", glyphs::bar(done, total, 10));
    let active_agents = v.board.active_agents();
    let roster_summary = (!active_agents.is_empty()).then(|| {
        active_agents
            .iter()
            .map(|a| {
                let star = if v.board.master.as_deref() == Some(a.handle.as_str()) {
                    "*"
                } else {
                    ""
                };
                format!("@{}{star}", a.handle)
            })
            .collect::<Vec<_>>()
            .join(" ")
    });
    let mut extra: Vec<&str> = v.presence.map(Presence::label).into_iter().collect();
    if let Some(r) = roster_summary.as_deref() {
        extra.push(r);
    }
    extra.extend(v.board.about.as_deref());
    let head = match extra.is_empty() {
        false => {
            // Presence and the description follow the name, dim, and are what gets cut.
            let mut line = row(&format!("{title} · {}", extra.join(" · ")), &right, w, HEAD);
            let left = line.spans.remove(0).content.into_owned();
            let parts = styled(left, &[(title.len(), HEAD)], DIM);
            line.spans.splice(0..0, parts.spans);
            line
        }
        true => row(&title, &right, w, HEAD),
    };
    let line_at = |y: u16| Rect::new(area.x, y, area.width, 1);
    f.render_widget(Paragraph::new(head), line_at(area.y));

    for win in windows {
        let is_focus = win.pane == focus;
        render_window(f, win, is_focus, v.selected);
    }

    let bottom = area.y + area.height - 1;
    if let Some(r) = resume
        && area.height >= 3
    {
        f.render_widget(Paragraph::new(r), line_at(bottom - 1));
    }
    if area.height >= 2 {
        let footer = match v.notice {
            Some(n) => fit(n, w),
            None => footer_text(is_past(v), v.pending_only, w),
        };
        f.render_widget(Paragraph::new(Line::styled(footer, DIM)), line_at(bottom));
    }
}

/// Sorted active agents for recipient selection: master first, then handle order.
fn compose_active_agents(board: &Board) -> Vec<&crate::replay::AgentInfo> {
    let mut active = board.active_agents();
    active.sort_by(|a, b| {
        let am = board.master.as_deref() == Some(a.handle.as_str());
        let bm = board.master.as_deref() == Some(b.handle.as_str());
        (!am, a.handle.as_str()).cmp(&(!bm, b.handle.as_str()))
    });
    active
}

/// Ordered recipient choices for Tab cycling: `None` (auto/master) followed by explicit handles
/// distinct from the auto target.
fn compose_recipient_slots(board: &Board) -> Vec<Option<String>> {
    let active = compose_active_agents(board);
    if active.is_empty() {
        return vec![None];
    }
    let auto_handle = board
        .master
        .as_deref()
        .filter(|m| active.iter().any(|a| a.handle == *m))
        .or_else(|| active.first().map(|a| a.handle.as_str()));
    let mut slots = vec![None];
    for a in &active {
        if Some(a.handle.as_str()) != auto_handle {
            slots.push(Some(a.handle.clone()));
        }
    }
    slots
}

/// The compose box: over the bottom of the screen, its keys in the footer row.
fn render_compose(f: &mut Frame, area: Rect, c: &Compose, presence: Presence, board: &Board) {
    if area.height < 4 || area.width < 10 {
        return;
    }
    let h = 6.min(area.height - 1);
    let bottom = area.y + area.height - 1;
    let r = Rect::new(area.x, bottom - h, area.width, h);
    let active = compose_active_agents(board);
    let can_switch = active.len() > 1 || c.to.is_some();
    let target_label = if board.agents.is_empty() {
        None
    } else if let Some(explicit) = c.to.as_deref() {
        let mode = board
            .agents
            .get(explicit)
            .map(|a| if a.active { a.mode.word() } else { "offline" })
            .unwrap_or("agent");
        Some(format!("@{explicit} ({mode})"))
    } else {
        board
            .master
            .as_deref()
            .and_then(|m| active.iter().find(|a| a.handle == m).copied())
            .or_else(|| active.first().copied())
            .map(|auto| format!("@{} ({})", auto.handle, auto.mode.word()))
    };
    let msg_keys = if can_switch {
        "[enter] send  [Tab] recipient  [Esc] cancel"
    } else {
        "[enter] send  [Esc] cancel"
    };
    let (title, hint, right_tag, keys) = match c.kind {
        ComposeKind::Message(None) => (
            match target_label {
                Some(ref lbl) => format!(" Message to {lbl} "),
                None => " Message to the agent ".to_string(),
            },
            "Anything: a correction, a new focus, a question, an idea.".to_string(),
            format!(" {} ", presence.label()),
            msg_keys,
        ),
        ComposeKind::Message(Some(target)) => (
            match target_label {
                Some(ref lbl) => format!(" Message on {target} -> {lbl} "),
                None => format!(" Message on {target} "),
            },
            format!("Stays in {target}'s thread; the agent replies here."),
            format!(" {} ", presence.label()),
            msg_keys,
        ),
        ComposeKind::Rename => (
            " Rename project ".to_string(),
            "Display name (max 40 characters; folder and path stay unchanged).".to_string(),
            format!(" {}/40 ", c.text.chars().count()),
            "[enter] save  [Esc] cancel",
        ),
    };
    let lines = vec![Line::styled(hint, DIM), Line::raw(format!("{}▏", c.text))];
    let block = Block::bordered()
        .border_type(BorderType::Thick)
        .padding(ratatui::widgets::Padding::horizontal(1))
        .title(Line::styled(title, HEAD))
        .title(Line::styled(right_tag, DIM).right_aligned());
    f.render_widget(Clear, r);
    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .block(block),
        r,
    );
    let foot = Rect::new(area.x, bottom, area.width, 1);
    f.render_widget(Clear, foot);
    f.render_widget(
        Paragraph::new(Line::styled(fit(keys, area.width as usize), DIM)),
        foot,
    );
}

fn log_stamp(path: &Path) -> Option<(u64, std::time::SystemTime)> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// Where an open task card came from: the screen and its windows, and the plan the card
/// reads from (pinned, so a new plan does not switch it).
#[derive(Clone, Copy)]
struct CardFrom {
    screen: Screen,
    scrolls: [u16; 4],
    focus: Pane,
    selected: Option<Target>,
    sel_index: usize,
    plan: usize,
}

struct App {
    root: Option<PathBuf>,
    name: String,
    store: Option<Store>,
    board: Board,
    delivery: HashMap<TaskId, Delivery>,
    cache: HashMap<String, bool>,
    git_repo: bool,
    /// The timeline and card scroll.
    scroll: u16,
    /// The project screen's window scrolls, by `Pane::index`.
    scrolls: [u16; 4],
    /// The project screen window keys act on.
    focus: Pane,
    stamp: Option<(u64, std::time::SystemTime)>,
    last_delivery: Instant,
    last_poll: Instant,
    screen: Screen,
    /// The highlighted row on the plans and all-projects screens.
    cursor: usize,
    /// The selected line on the project and past-plan screens, by identity.
    selected: Option<Target>,
    /// Where `selected` last sat in its window, for the fallback after it vanishes.
    sel_index: usize,
    /// The terminal area last seen, for selection upkeep outside key and mouse events.
    area: Rect,
    home: Option<PathBuf>,
    rows: Vec<ProjectSummary>,
    all_by_activity: bool,
    last_all: Instant,
    /// The open project came from the all projects screen, so Esc goes back there.
    from_all: bool,
    /// One-line message shown in place of the footer.
    notice: Option<String>,
    /// Where the open task card came from, to go back to.
    card_from: Option<CardFrom>,
    /// What the left button went down on: a click activates on release over the
    /// same line, so a drag (text selection) never sends a recall.
    pressed: Option<Target>,
    /// Show only pending and failed tasks. Lives as long as the viewer, not saved.
    pending_only: bool,
    /// How many recent events the project screen lists; see `ProjectView::recent`.
    recent: usize,
    /// The highlighted item of the question card's reply menu.
    menu: usize,
    /// The message being written to the agent, while the compose box is open.
    compose: Option<Compose>,
    /// Whether an agent is there to read what the user sends.
    presence: Presence,
    /// Open remote project (mutually exclusive with `store`).
    remote: Option<RemoteProject>,
    /// When launched with `--server NAME`, restrict the all-projects screen to this server.
    only_server: Option<String>,
    /// Connected remote server clients keyed by server name.
    remote_clients: HashMap<String, estado_client::Client>,
    /// Synthetic `remote://server/id` -> remote project metadata for the all-projects screen.
    remote_refs: HashMap<PathBuf, RemoteProjectRef>,
    /// Background SSE listeners for connected remote servers.
    watchers: Option<RemoteWatchers>,
}

/// What the compose box is editing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ComposeKind {
    Message(Option<EntityId>),
    Rename,
}

/// Text being written in the compose box (a message to the agent or a project rename).
#[derive(Clone, Debug, PartialEq)]
pub struct Compose {
    pub kind: ComposeKind,
    pub text: String,
    pub to: Option<String>,
}

/// Said after a reply or message when no agent runs: it waits in the log.
const NO_AGENT: &str = "no agent is running, the next session reads it";

impl App {
    fn new(start: Start) -> std::io::Result<App> {
        App::new_with(start, registry::home())
    }

    fn new_with(start: Start, home: Option<PathBuf>) -> std::io::Result<App> {
        let mut app = App {
            root: None,
            name: String::new(),
            store: None,
            board: Board::new(),
            delivery: HashMap::new(),
            cache: HashMap::new(),
            git_repo: false,
            scroll: 0,
            scrolls: [0; 4],
            focus: Pane::Tasks,
            stamp: None,
            last_delivery: Instant::now(),
            last_poll: Instant::now(),
            screen: Screen::Project,
            cursor: 0,
            selected: None,
            sel_index: 0,
            area: Rect::new(0, 0, 80, 24),
            pressed: None,
            home,
            rows: Vec::new(),
            all_by_activity: false,
            last_all: Instant::now(),
            from_all: false,
            notice: None,
            card_from: None,
            pending_only: false,
            recent: 0,
            menu: 0,
            compose: None,
            presence: Presence::Absent,
            remote: None,
            only_server: None,
            remote_clients: HashMap::new(),
            remote_refs: HashMap::new(),
            watchers: None,
        };
        match start {
            Start::Project(root) => app.load_project(root)?,
            Start::All => app.enter_all(),
            Start::Server(name) => {
                app.only_server = Some(name);
                app.enter_all();
            }
        }
        Ok(app)
    }

    fn load_project(&mut self, root: PathBuf) -> std::io::Result<()> {
        let store = Store::new(root.clone());
        let board = store
            .board()
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        self.remote = None;
        self.name = board.display_name(&root);
        self.git_repo = git::is_repo(&root);
        self.board = board;
        self.stamp = log_stamp(&store.log_path());
        self.delivery.clear();
        self.cache.clear();
        self.root = Some(root);
        self.store = Some(store);
        self.refresh_delivery();
        self.refresh_presence();
        self.go(Screen::Project);
        Ok(())
    }

    fn load_remote_project(
        &mut self,
        rref: RemoteProjectRef,
        presence: Presence,
    ) -> std::io::Result<()> {
        let client = match self.remote_clients.get(&rref.server).cloned() {
            Some(c) => c,
            None => {
                let home = self
                    .home
                    .as_deref()
                    .ok_or_else(|| std::io::Error::other("HOME is not set"))?;
                let (c, _) =
                    remote::connect_server(home, &rref.server).map_err(std::io::Error::other)?;
                self.remote_clients.insert(rref.server.clone(), c.clone());
                c
            }
        };
        let rp = RemoteProject::open(
            rref.server.clone(),
            client,
            rref.project_id.clone(),
            rref.name.clone(),
            presence,
        )
        .map_err(std::io::Error::other)?;
        self.git_repo = false;
        self.board = rp.board();
        self.name = rp.display_name_for(&self.board);
        self.stamp = None;
        self.delivery.clear();
        self.cache.clear();
        self.root = Some(PathBuf::from(format!(
            "remote://{}/{}",
            rref.server, rref.project_id
        )));
        self.store = None;
        self.presence = rp.presence;
        self.remote = Some(rp);
        self.refresh_delivery();
        self.go(Screen::Project);
        Ok(())
    }

    /// Fresh entry or return from a project: the cursor lands on the open project's row,
    /// else on row 0.
    fn enter_all(&mut self) {
        self.cursor = 0;
        self.refresh_rows(self.root.clone());
        self.go(Screen::All);
    }

    /// Re-summarize every registered project (local + saved remote servers), keeping selection.
    fn refresh_rows(&mut self, keep: Option<PathBuf>) {
        let mut rows: Vec<ProjectSummary> = if self.only_server.is_none() {
            self.home
                .as_deref()
                .map(registry::list)
                .unwrap_or_default()
                .iter()
                .map(|r| all::summarize(r))
                .collect()
        } else {
            Vec::new()
        };

        self.remote_refs.clear();
        if let Some(home) = self.home.as_deref() {
            let has_remote = self.only_server.is_some()
                || !estado_client::servers::load_servers(home).is_empty();
            if has_remote {
                let remote::RemoteFetch {
                    clients,
                    items: remote_items,
                    offline,
                } = remote::fetch_all_remote(home, self.only_server.as_deref());
                let clients_changed = clients.len() != self.remote_clients.len()
                    || clients.keys().any(|k| !self.remote_clients.contains_key(k));
                for (name, c) in clients {
                    self.remote_clients.insert(name, c);
                }
                if (self.watchers.is_none() || clients_changed) && !self.remote_clients.is_empty() {
                    self.watchers = Some(RemoteWatchers::spawn(&self.remote_clients));
                }
                for (summary, rref) in remote_items {
                    self.remote_refs.insert(summary.root.clone(), rref);
                    rows.push(summary);
                }
                if !offline.is_empty() {
                    self.notice = Some(format!("offline: {}", offline.join(", ")));
                }
            }
        }

        if self.all_by_activity {
            all::sort_by_activity(&mut rows);
        } else {
            all::sort(&mut rows);
        }
        if let Some(i) = keep.and_then(|k| rows.iter().position(|r| r.root == k)) {
            self.cursor = i;
        }
        self.cursor = self.cursor.min(rows.len().saturating_sub(1));
        self.rows = rows;
        self.last_all = Instant::now();
    }

    fn key_all(&mut self, k: KeyEvent) -> bool {
        self.notice = None;
        match k.code {
            KeyCode::Char('q') => return true,
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return true,
            KeyCode::Char('j') | KeyCode::Down => {
                self.cursor = (self.cursor + 1).min(self.rows.len().saturating_sub(1));
            }
            KeyCode::Char('k') | KeyCode::Up => self.cursor = self.cursor.saturating_sub(1),
            KeyCode::Enter => {
                if let Some(r) = self.rows.get(self.cursor).filter(|r| !r.missing) {
                    let (root, name, pres) = (
                        r.root.clone(),
                        r.name.clone(),
                        r.presence.unwrap_or(Presence::Absent),
                    );
                    let res = if let Some(rref) = self.remote_refs.get(&root).cloned() {
                        self.load_remote_project(rref, pres)
                    } else {
                        self.load_project(root)
                    };
                    match res {
                        Ok(()) => self.from_all = true,
                        Err(e) => self.notice = Some(format!("cannot open {name}: {e}")),
                    }
                }
            }
            KeyCode::Char('s') => {
                let keep = self.rows.get(self.cursor).map(|r| r.root.clone());
                self.all_by_activity = !self.all_by_activity;
                if self.all_by_activity {
                    all::sort_by_activity(&mut self.rows);
                } else {
                    all::sort(&mut self.rows);
                }
                if let Some(i) = keep.and_then(|k| self.rows.iter().position(|r| r.root == k)) {
                    self.cursor = i;
                }
            }
            KeyCode::Char('f') => {
                if let (Some(r), Some(home)) = (self.rows.get(self.cursor), &self.home)
                    && r.missing
                    && !self.remote_refs.contains_key(&r.root)
                {
                    let _ = registry::forget(home, &r.root);
                    let keep = self.rows.get(self.cursor + 1).map(|r| r.root.clone());
                    self.refresh_rows(keep);
                }
            }
            _ => {}
        }
        false
    }

    fn refresh_delivery(&mut self) {
        if self.remote.is_some() {
            let plan = self.board.current();
            self.delivery = plan
                .visible_tasks()
                .iter()
                .map(|t| {
                    (
                        t.id,
                        Delivery {
                            committed: !t.commits.is_empty(),
                            on_remote: t.pushed.is_some(),
                            pr: t.pr.clone(),
                        },
                    )
                })
                .collect();
            self.last_delivery = Instant::now();
            return;
        }
        let Some(root) = &self.root else { return };
        if self.git_repo {
            // Only positive answers are final; a push may land at any time.
            self.cache.retain(|_, on_remote| *on_remote);
        }
        let plan = self.board.current();
        self.delivery = delivery_for(plan, root, &mut self.cache);
        self.last_delivery = Instant::now();
    }

    /// Reload when the log's (len, mtime) or remote SSE changed. True when the screen needs a redraw.
    fn poll_log(&mut self) -> bool {
        let remote_events = self
            .watchers
            .as_ref()
            .map(RemoteWatchers::drain)
            .unwrap_or_default();

        if self.screen == Screen::All {
            if !remote_events.is_empty() || all_due(self.last_all, Instant::now()) {
                let keep = self.rows.get(self.cursor).map(|r| r.root.clone());
                self.refresh_rows(keep);
                return true;
            }
            return false;
        }

        if self.remote.is_some() {
            let mut should_sync = false;
            let mut presence_changed = false;
            if let Some(rp) = self.remote.as_mut() {
                for ev in remote_events {
                    if let RemoteEvent::ProjectChanged {
                        server,
                        project_id,
                        presence,
                    } = ev
                        && server == rp.server
                        && project_id == rp.project_id
                    {
                        should_sync = true;
                        if let Some(p) = presence
                            && p != rp.presence
                        {
                            rp.presence = p;
                            presence_changed = true;
                        }
                    }
                }
            }
            if presence_changed && let Some(rp) = &self.remote {
                self.presence = rp.presence;
            }
            if should_sync || self.last_delivery.elapsed() >= DELIVERY_EVERY {
                let in_view = self.selection_in_view();
                let synced = self
                    .remote
                    .as_mut()
                    .and_then(|rp| rp.sync().ok())
                    .unwrap_or(false);
                self.last_delivery = Instant::now();
                if synced {
                    if let Some(rp) = &self.remote {
                        self.board = rp.board();
                        self.name = rp.display_name_for(&self.board);
                    }
                    self.refresh_delivery();
                    self.reconcile_selection();
                    if in_view {
                        self.follow();
                    }
                    self.clamp_card_scroll();
                    return true;
                }
            }
            return presence_changed;
        }

        let Some(store) = &self.store else {
            return false;
        };
        let changed = log_stamp(&store.log_path()) != self.stamp;
        if changed {
            // A selection in view stays in view; one the wheel scrolled away from stays put.
            let in_view = self.selection_in_view();
            self.reload_board();
            self.reconcile_selection();
            if in_view {
                self.follow();
            }
            self.clamp_card_scroll();
            return true;
        }
        if self.last_delivery.elapsed() >= DELIVERY_EVERY {
            self.refresh_delivery();
            self.refresh_presence();
            return true;
        }
        false
    }

    /// A live reload may have shrunk the open card: keep its scroll inside it.
    fn clamp_card_scroll(&mut self) {
        let max = match self.screen {
            Screen::Card(id) => self.card_plan().map_or(0, |p| {
                card::max_scroll(p, id, &clock::now(), self.area, self.on_remote(id))
            }),
            Screen::Question(q) => self.card_plan().map_or(0, |p| {
                qcard::max_scroll(
                    p,
                    q,
                    clock::now().timestamp(),
                    self.area,
                    self.menu_cursor(q),
                )
            }),
            Screen::Decision(d) => self.card_plan().map_or(0, |p| {
                dcard::max_scroll(p, d, clock::now().timestamp(), self.area)
            }),
            _ => return,
        };
        self.scroll = self.scroll.min(max);
    }

    /// Re-read the log into the board (local file or remote `/log`).
    fn reload_board(&mut self) {
        if let Some(rp) = self.remote.as_mut() {
            if rp.sync().is_ok() {
                self.board = rp.board();
                self.name = rp.display_name_for(&self.board);
            }
            self.presence = rp.presence;
            self.refresh_delivery();
            return;
        }
        let Some(store) = &self.store else { return };
        self.stamp = log_stamp(&store.log_path());
        if let Ok(b) = store.board() {
            self.board = b;
            if let Some(root) = &self.root {
                self.name = self.board.display_name(root);
            }
        }
        self.refresh_delivery();
        self.refresh_presence();
    }

    /// Look again whether an agent is there (on reloads and every `DELIVERY_EVERY`).
    fn refresh_presence(&mut self) {
        if let Some(root) = &self.root {
            self.presence = crate::presence::of(root, std::time::SystemTime::now());
        }
    }

    fn view(&self, plan: usize) -> ProjectView<'_> {
        let current = plan + 1 == self.board.plans.len();
        ProjectView {
            name: &self.name,
            board: &self.board,
            plan,
            delivery: &self.delivery,
            // Delivery markers are only tracked for the current plan.
            git_repo: self.git_repo && current,
            now: clock::now().timestamp(),
            scrolls: self.scrolls,
            focus: self.focus,
            home: registry::home(),
            selected: self.selected,
            notice: self.notice.as_deref(),
            presence: current.then_some(self.presence),
            pending_only: self.pending_only,
            recent: self.recent,
        }
    }

    /// The project or past-plan view on screen, if that is the current screen.
    fn project_view(&self) -> Option<ProjectView<'_>> {
        match self.screen {
            Screen::Project => Some(self.view(self.last_plan())),
            Screen::PastPlan(i) => Some(self.view(i)),
            _ => None,
        }
    }

    /// Keep `selected` pointing at something that is on screen: the same item when it still
    /// is, else the item now at its old position in the focused window (the nearest one).
    /// The focus moves to Tasks when its window is gone.
    fn reconcile_selection(&mut self) {
        let Some(v) = self.project_view() else { return };
        // Window contents may have shrunk: keep every stored scroll inside its window.
        let maxes = Pane::ALL.map(|p| pane_size(&v, self.area, p).1);
        for (s, max) in self.scrolls.iter_mut().zip(maxes) {
            *s = (*s).min(max);
        }
        let Some(v) = self.project_view() else { return };
        let focus = focused(&v, self.area);
        let Some(sel) = self.selected else {
            self.focus = focus;
            return;
        };
        let pane = Pane::of(sel);
        let ts = pane_targets(&v, self.area, pane);
        match ts.iter().position(|t| *t == sel) {
            Some(i) => {
                self.sel_index = i;
                self.focus = pane;
            }
            None if pane == focus => {
                let i = self.sel_index.min(ts.len().saturating_sub(1));
                self.selected = ts.get(i).copied();
                self.sel_index = i;
            }
            // Its window is gone: the focused one's first line in view.
            None => self.focus_pane(focus),
        }
    }

    /// Focus `pane` and select its first line in view (nothing when it has no lines).
    fn focus_pane(&mut self, pane: Pane) {
        let Some(v) = self.project_view() else { return };
        let ts = pane_targets(&v, self.area, pane);
        let first = (self.scrolls[pane.index()] as usize).min(ts.len().saturating_sub(1));
        self.focus = pane;
        self.selected = ts.get(first).copied();
        self.sel_index = first;
    }

    /// Is the selected line inside its window's view?
    fn selection_in_view(&self) -> bool {
        let (Some(v), Some(sel)) = (self.project_view(), self.selected) else {
            return false;
        };
        let p = parts(&v, self.area);
        p.window(Pane::of(sel)).is_some_and(|w| {
            w.lines
                .iter()
                .position(|l| l.target == Some(sel))
                .is_some_and(|i| {
                    i >= w.scroll as usize && i < w.scroll as usize + w.inner.height as usize
                })
        })
    }

    /// Select `t` and focus its window.
    fn select(&mut self, t: Target) {
        self.selected = Some(t);
        self.focus = Pane::of(t);
        if let Some(v) = self.project_view()
            && let Some(i) = pane_targets(&v, self.area, self.focus)
                .iter()
                .position(|x| *x == t)
        {
            self.sel_index = i;
        }
    }

    /// Scroll `pane` so the selection stays visible.
    fn follow(&mut self) {
        if let (Some(v), Some(sel)) = (self.project_view(), self.selected)
            && let Some((pane, s)) = follow_scroll(&v, self.area, sel)
        {
            self.scrolls[pane.index()] = s;
        }
    }

    /// Move the selection `delta` lines inside the focused window, stopping at its ends, and
    /// scroll to keep it visible. From no selection, the first line in view is selected.
    fn move_selection(&mut self, delta: i32) {
        let Some(v) = self.project_view() else { return };
        let pane = focused(&v, self.area);
        let ts = pane_targets(&v, self.area, pane);
        let (_, max) = pane_size(&v, self.area, pane);
        let i = pane.index();
        if ts.is_empty() {
            let s = self.scrolls[i] as i64 + delta as i64;
            self.scrolls[i] = s.clamp(0, max as i64) as u16;
            return;
        }
        let cur = self
            .selected
            .filter(|s| Pane::of(*s) == pane)
            .and_then(|s| ts.iter().position(|t| *t == s));
        let new = match cur {
            None => (self.scrolls[i] as usize).min(ts.len() - 1),
            Some(c) => (c as i64 + delta as i64).clamp(0, ts.len() as i64 - 1) as usize,
        };
        self.selected = Some(ts[new]);
        self.sel_index = new;
        self.focus = pane;
        self.follow();
    }

    /// The focused window's page: its height inside the borders, at least one line.
    fn page(&self) -> i32 {
        self.project_view().map_or(1, |v| {
            let pane = focused(&v, self.area);
            pane_size(&v, self.area, pane).0.max(1) as i32
        })
    }

    /// Tab (`dir` 1) or Shift-Tab (-1): focus the next or previous window on screen and
    /// select its first line in view.
    fn cycle_focus(&mut self, dir: i32) {
        self.reconcile_selection();
        let Some(v) = self.project_view() else { return };
        let ps = panes(&v, self.area);
        if ps.is_empty() {
            return;
        }
        let cur = focused(&v, self.area);
        let at = ps.iter().position(|p| *p == cur).unwrap_or(0) as i32;
        let pane = ps[(at + dir).rem_euclid(ps.len() as i32) as usize];
        self.focus_pane(pane);
    }

    /// Enter or click on a selected line.
    fn activate(&mut self, t: Target) {
        let plan = match self.screen {
            Screen::PastPlan(i) => i,
            _ => self.last_plan(),
        };
        let Some(p) = self.board.plans.get(plan) else {
            return;
        };
        match t {
            // Enter/click on a question safely opens the question card (no accidental reply write).
            // Use `y` on the project list for quick-accept, or choose an action inside the card.
            Target::Question(q) => self.open_details(Target::Question(q)),
            Target::Task(id) => self.open_task(id),
            Target::Decision(d) => self.open_decision(d),
            Target::Event(i) => {
                if let Some(crate::event::Event::Decide { d, .. }) =
                    p.timeline.get(i).and_then(|it| it.event.as_ref())
                {
                    let d = *d;
                    return self.open_decision(d);
                }
                let task = p
                    .timeline
                    .get(i)
                    .and_then(|it| it.event.as_ref())
                    .and_then(|ev| {
                        card::event_task(ev).or_else(|| {
                            card::event_question(ev).and_then(|q| p.questions.get(&q)?.task)
                        })
                    });
                match task {
                    Some(id) => self.open_task(id),
                    None => self.notice = Some("this event is not about a task".to_string()),
                }
            }
        }
    }

    /// → on a line: a question's card, else what Enter opens.
    fn open_details(&mut self, t: Target) {
        match t {
            Target::Question(q) => {
                if !matches!(self.screen, Screen::Project | Screen::PastPlan(_)) {
                    return;
                }
                self.remember_card_origin();
                self.screen = Screen::Question(q);
                self.scroll = 0;
                self.menu = self
                    .card_plan()
                    .and_then(|p| p.questions.get(&q))
                    .map_or(0, qcard::default_item);
                self.scroll = self.menu_scroll(q);
            }
            _ => self.activate(t),
        }
    }

    fn open_decision(&mut self, d: DId) {
        if !matches!(self.screen, Screen::Project | Screen::PastPlan(_)) {
            return;
        }
        self.remember_card_origin();
        self.screen = Screen::Decision(d);
        self.scroll = 0;
    }

    /// The question card's menu cursor, when its replies are on: an open question of the
    /// live plan, opened from the live project screen.
    fn menu_cursor(&self, q: QId) -> Option<usize> {
        let last = self.last_plan();
        let live = self
            .card_from
            .is_some_and(|c| c.screen == Screen::Project && c.plan == last);
        let open = self
            .card_plan()
            .and_then(|p| p.questions.get(&q))
            .is_some_and(|x| x.state == crate::replay::QState::Open);
        (live && open).then_some(self.menu)
    }

    /// The card scroll that keeps the menu's highlight in view.
    fn menu_scroll(&self, q: QId) -> u16 {
        match (self.card_plan(), self.menu_cursor(q)) {
            (Some(p), Some(c)) => {
                qcard::follow(p, q, clock::now().timestamp(), self.area, c, self.scroll)
            }
            _ => self.scroll,
        }
    }

    fn remember_card_origin(&mut self) {
        let plan = match self.screen {
            Screen::PastPlan(i) => i,
            _ => self.last_plan(),
        };
        self.card_from = Some(CardFrom {
            screen: self.screen,
            scrolls: self.scrolls,
            focus: self.focus,
            selected: self.selected,
            sel_index: self.sel_index,
            plan,
        });
    }

    /// Open the card of task `id`, remembering where to come back to.
    fn open_task(&mut self, id: TaskId) {
        if !matches!(self.screen, Screen::Project | Screen::PastPlan(_)) {
            return;
        }
        let plan = match self.screen {
            Screen::PastPlan(i) => i,
            _ => self.last_plan(),
        };
        if self
            .board
            .plans
            .get(plan)
            .and_then(|p| p.task(id))
            .is_none()
        {
            self.notice = Some(format!("task {id} was deleted"));
            return;
        }
        self.remember_card_origin();
        self.screen = Screen::Card(id);
        self.scroll = 0;
    }

    /// Leave the card: same screen, windows, scrolls and selection as before.
    fn close_card(&mut self) {
        match self.card_from.take() {
            Some(c) => {
                self.screen = c.screen;
                self.scrolls = c.scrolls;
                self.focus = c.focus;
                self.selected = c.selected;
                self.sel_index = c.sel_index;
                self.scroll = 0;
                self.reconcile_selection();
                self.follow();
            }
            None => self.go(Screen::Project),
        }
    }

    /// The plan the open card reads from.
    fn card_plan(&self) -> Option<&Plan> {
        let i = self.card_from.as_ref().map_or(self.last_plan(), |c| c.plan);
        self.board.plans.get(i)
    }

    /// Pass the agent the user's reply to question `q` (`how` none: ask it again), through
    /// the same write path as `estado recall`. Whatever the store says about `q` now, not what
    /// the screen showed.
    fn reply(&mut self, q: QId, how: Option<RecallHow>, n: Option<u8>) {
        if matches!(self.screen, Screen::PastPlan(_)) {
            self.notice = Some(format!(
                "{q} belongs to an older plan and cannot be recalled"
            ));
            return;
        }
        let res: Result<(), CmdError> = if let Some(rp) = &self.remote {
            rp.reply(q, how, n).map_err(CmdError::Usage)
        } else {
            let (Some(store), Some(root)) = (&self.store, &self.root) else {
                return;
            };
            commands::run_write(store, &Cmd::Recall { q, how, n }, root).map(|_| ())
        };
        let notice = match res {
            Ok(()) => match how {
                None => format!("{q} queued for the agent"),
                Some(RecallHow::Accept) => {
                    format!("{q}: pick accepted; sent to the agent")
                }
                Some(RecallHow::Reject) => {
                    format!("{q}: pick rejected; the agent asks what you want")
                }
                Some(RecallHow::Option) => {
                    format!("{q}: option {} sent to the agent", n.unwrap_or(0))
                }
            },
            Err(CmdError::Usage(m)) if m.contains("is not open") => {
                format!("{q} is no longer open")
            }
            Err(CmdError::Usage(m)) => m,
            Err(CmdError::Io(m)) => format!("could not write the log: {m}"),
        };
        self.reload_board();
        let waits = self.presence == Presence::Absent && !notice.contains("no longer open");
        self.notice = Some(if waits {
            format!("{notice}; {NO_AGENT}")
        } else {
            notice
        });
        // Show the new state at once; the board may also have been stale.
        self.reconcile_selection();
    }

    /// Submit the compose box (send a message or rename the project).
    fn send_message(&mut self) {
        let Some(c) = self.compose.clone() else {
            return;
        };
        if c.text.trim().is_empty() {
            return;
        }
        let trimmed = c.text.trim().to_string();
        match c.kind {
            ComposeKind::Rename => {
                let res: Result<(), CmdError> = if let Some(rp) = &self.remote {
                    rp.rename_project(&trimmed).map_err(CmdError::Io)
                } else {
                    let (Some(store), Some(root)) = (&self.store, &self.root) else {
                        return;
                    };
                    let cmd = Cmd::Name {
                        text: Some(trimmed.clone()),
                    };
                    commands::run_write(store, &cmd, root).map(|_| ())
                };
                let notice = match res {
                    Ok(()) => {
                        self.compose = None;
                        self.reload_board();
                        format!("renamed project to \"{trimmed}\"")
                    }
                    Err(CmdError::Usage(m)) => m,
                    Err(CmdError::Io(m)) => format!("could not rename project: {m}"),
                };
                self.notice = Some(notice);
            }
            ComposeKind::Message(target) => {
                let res: Result<String, CmdError> = if let Some(rp) = &self.remote {
                    rp.send_message_on(&trimmed, target).map_err(CmdError::Io)
                } else {
                    let (Some(store), Some(root)) = (&self.store, &self.root) else {
                        return;
                    };
                    let cmd = Cmd::Message {
                        args: vec![trimmed],
                        to: c.to.clone(),
                        on: target,
                        from: None,
                    };
                    commands::run_write(store, &cmd, root).map(|out| {
                        out.stdout
                            .split_whitespace()
                            .next()
                            .unwrap_or("")
                            .to_string()
                    })
                };
                let notice = match res {
                    Ok(m) => {
                        self.compose = None;
                        self.reload_board();
                        if self.presence == Presence::Absent {
                            format!("{m} saved; {NO_AGENT}")
                        } else {
                            format!("{m} sent; the agent reads it when it has a chance")
                        }
                    }
                    Err(CmdError::Usage(m)) => m,
                    Err(CmdError::Io(m)) => format!("could not write the log: {m}"),
                };
                self.notice = Some(notice);
            }
        }
    }

    /// Pasted text: into the compose box as one line; ignored anywhere else.
    fn paste(&mut self, text: &str) {
        if let Some(c) = self.compose.as_mut() {
            let flat: Vec<&str> = text.lines().map(str::trim_end).collect();
            c.text.push_str(&flat.join(" "));
        }
    }

    /// Keys while the compose box is open: they all belong to it.
    fn key_compose(&mut self, k: KeyEvent) -> bool {
        let Some(kind) = self.compose.as_ref().map(|c| c.kind) else {
            return false;
        };
        match k.code {
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return true,
            KeyCode::Esc => self.compose = None,
            KeyCode::Tab if matches!(kind, ComposeKind::Message(_)) => {
                let slots = compose_recipient_slots(&self.board);
                if let Some(c) = self.compose.as_mut() {
                    let idx = slots.iter().position(|s| s == &c.to);
                    let next = match idx {
                        Some(i) => (i + 1) % slots.len(),
                        None => 0,
                    };
                    c.to = slots[next].clone();
                }
            }
            KeyCode::Backspace => {
                if let Some(c) = self.compose.as_mut() {
                    c.text.pop();
                }
            }
            KeyCode::Enter => self.send_message(),
            KeyCode::Char(ch) if !k.modifiers.contains(KeyModifiers::CONTROL) => {
                if let Some(c) = self.compose.as_mut() {
                    c.text.push(ch);
                }
            }
            _ => {}
        }
        false
    }

    fn mouse(&mut self, m: MouseEvent, area: Rect) {
        self.area = area;
        // While a message is being written, only the keyboard counts.
        if self.compose.is_some() {
            return;
        }
        let wheel = |code| KeyEvent::new(code, KeyModifiers::NONE);
        let over = self
            .project_view()
            .and_then(|v| hit(&v, area, m.column, m.row));
        match m.kind {
            // On the project screens the wheel scrolls the window under the pointer.
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp
                if matches!(self.screen, Screen::Project | Screen::PastPlan(_)) =>
            {
                let Some((pane, _)) = over else { return };
                let Some(v) = self.project_view() else { return };
                let (_, max) = pane_size(&v, area, pane);
                let s = &mut self.scrolls[pane.index()];
                *s = if m.kind == MouseEventKind::ScrollDown {
                    (*s + 1).min(max)
                } else {
                    s.saturating_sub(1)
                };
            }
            MouseEventKind::ScrollDown => {
                self.key(wheel(KeyCode::Char('j')), area);
            }
            MouseEventKind::ScrollUp => {
                self.key(wheel(KeyCode::Char('k')), area);
            }
            MouseEventKind::Down(MouseButton::Left) => {
                self.notice = None;
                self.pressed = None;
                if let Some((pane, target)) = over {
                    self.pressed = target;
                    match target {
                        Some(t) => self.select(t),
                        // A border or an empty row of the window the selection is in: just
                        // focus it. Of another window: its first line in view.
                        None if self.selected.is_some_and(|s| Pane::of(s) == pane) => {
                            self.focus = pane;
                        }
                        None => self.focus_pane(pane),
                    }
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                let pressed = self.pressed.take();
                if let (Some((_, Some(t))), Some(p)) = (over, pressed)
                    && t == p
                {
                    self.activate(t);
                }
            }
            _ => {}
        }
    }

    /// The project row's git check for this task, so the card shows the same 🌐.
    fn on_remote(&self, id: TaskId) -> bool {
        self.delivery.get(&id).is_some_and(|d| d.on_remote)
    }

    fn last_plan(&self) -> usize {
        self.board.plans.len().saturating_sub(1)
    }

    fn draw(&self, f: &mut Frame) {
        let area = f.area();
        match self.screen {
            Screen::All => all::render_all_sorted(
                f,
                area,
                &self.rows,
                self.cursor,
                clock::now().timestamp(),
                self.notice.as_deref(),
                self.all_by_activity,
            ),
            Screen::Project => {
                render_project(f, area, &self.view(self.last_plan()));
            }
            Screen::PastPlan(i) => render_project(f, area, &self.view(i)),
            Screen::Timeline(i) => {
                if let Some(p) = self.board.plans.get(i) {
                    timeline::render_timeline(f, area, p, self.scroll);
                }
            }
            Screen::Plans => plans::render_plans(f, area, &self.board, self.cursor),
            Screen::Decision(d) => {
                if let Some(p) = self.card_plan() {
                    dcard::render(f, area, p, d, clock::now().timestamp(), self.scroll);
                }
            }
            Screen::Question(q) => {
                if let Some(p) = self.card_plan() {
                    let cursor = self.menu_cursor(q);
                    qcard::render(f, area, p, q, clock::now().timestamp(), self.scroll, cursor);
                }
            }
            Screen::Card(id) => {
                if let Some(p) = self.card_plan() {
                    let owner_color = p
                        .task(id)
                        .and_then(|t| t.owner.as_deref())
                        .and_then(|o| self.board.agents.get(o))
                        .map(|info| super::colors::agent_color(&info.color));
                    card::render_with_owner_color(
                        f,
                        area,
                        p,
                        id,
                        &clock::now(),
                        self.scroll,
                        self.on_remote(id),
                        owner_color,
                    );
                }
            }
        }
        if let Some(c) = &self.compose {
            render_compose(f, area, c, self.presence, &self.board);
        }
    }

    fn go(&mut self, screen: Screen) {
        self.screen = screen;
        self.scroll = 0;
        self.scrolls = [0; 4];
        self.focus = Pane::Tasks;
        self.selected = None;
        self.sel_index = 0;
    }

    /// Returns true to quit.
    fn key(&mut self, k: KeyEvent, area: Rect) -> bool {
        if k.kind != KeyEventKind::Press {
            return false;
        }
        self.area = area;
        self.notice = None;
        if self.compose.is_some() {
            return self.key_compose(k);
        }
        if self.screen == Screen::All {
            return self.key_all(k);
        }
        if self.screen == Screen::Project && k.code == KeyCode::Char('r') {
            let current = self.board.name.clone().unwrap_or_else(|| {
                if let Some(rp) = &self.remote {
                    rp.name.clone()
                } else {
                    self.name.clone()
                }
            });
            self.compose = Some(Compose {
                kind: ComposeKind::Rename,
                text: current,
                to: None,
            });
            return false;
        }
        if k.code == KeyCode::Char('m') {
            let live_card = self.card_from.is_none_or(|f| f.plan == self.last_plan());
            let target = match self.screen {
                Screen::Project => Some(None),
                Screen::Card(id) if live_card => Some(Some(EntityId::Task(id))),
                Screen::Question(q) if live_card => Some(Some(EntityId::Question(q))),
                Screen::Decision(d) if live_card => Some(Some(EntityId::Decision(d))),
                _ => None,
            };
            if let Some(target) = target {
                // Default a Task Card thread message to the task's active owner when active.
                let default_to = match target {
                    Some(EntityId::Task(id)) => self
                        .board
                        .current()
                        .task(id)
                        .and_then(|t| t.owner.as_deref())
                        .filter(|owner| self.board.agents.get(*owner).is_some_and(|a| a.active))
                        .map(String::from),
                    _ => None,
                };
                self.compose = Some(Compose {
                    kind: ComposeKind::Message(target),
                    text: String::new(),
                    to: default_to,
                });
                return false;
            }
        }
        let max = match self.screen {
            Screen::Project | Screen::PastPlan(_) => 0,
            Screen::Timeline(i) => self
                .board
                .plans
                .get(i)
                .map_or(0, |p| timeline::max_scroll(p, area)),
            Screen::Card(id) => self.card_plan().map_or(0, |p| {
                card::max_scroll(p, id, &clock::now(), area, self.on_remote(id))
            }),
            Screen::Question(q) => self.card_plan().map_or(0, |p| {
                qcard::max_scroll(p, q, clock::now().timestamp(), area, self.menu_cursor(q))
            }),
            Screen::Decision(d) => self.card_plan().map_or(0, |p| {
                dcard::max_scroll(p, d, clock::now().timestamp(), area)
            }),
            Screen::Plans | Screen::All => 0,
        };
        if let Screen::Question(q) = self.screen {
            let how = match k.code {
                KeyCode::Char('y') => Some((Some(RecallHow::Accept), None)),
                KeyCode::Char('n') => Some((Some(RecallHow::Reject), None)),
                KeyCode::Char('a') => Some((None, None)),
                KeyCode::Char(c @ '1'..='9') => {
                    Some((Some(RecallHow::Option), Some(c as u8 - b'0')))
                }
                _ => None,
            };
            // With the reply menu on: arrows move the highlight and Enter sends it.
            let items = self
                .card_plan()
                .and_then(|p| p.questions.get(&q))
                .map_or(Vec::new(), qcard::menu);
            let how = match (k.code, self.menu_cursor(q)) {
                (KeyCode::Enter, Some(c)) => items.get(c).map(|it| (it.how, it.n)),
                (KeyCode::Up | KeyCode::Char('k'), Some(c)) => {
                    self.menu = c.saturating_sub(1);
                    self.scroll = self.menu_scroll(q);
                    return false;
                }
                (KeyCode::Down | KeyCode::Char('j'), Some(c)) => {
                    self.menu = (c + 1).min(items.len().saturating_sub(1));
                    self.scroll = self.menu_scroll(q);
                    return false;
                }
                _ => how,
            };
            if let Some((how, n)) = how {
                // Back on the list, where the 💬 shows the reply is on its way.
                self.close_card();
                self.reply(q, how, n);
                return false;
            }
        }
        let down = matches!(k.code, KeyCode::Char('j') | KeyCode::Down);
        let up = matches!(k.code, KeyCode::Char('k') | KeyCode::Up);
        let lists = matches!(self.screen, Screen::Project | Screen::PastPlan(_));
        // The card and timeline page by their visible height (title and footer rows aside).
        let page = area.height.saturating_sub(4).max(1);
        match k.code {
            KeyCode::Char('q') => return true,
            KeyCode::Char('c') if k.modifiers.contains(KeyModifiers::CONTROL) => return true,
            // Left arrow is a second Back key.
            KeyCode::Esc | KeyCode::Left => match self.screen {
                Screen::Card(_) | Screen::Question(_) | Screen::Decision(_) => self.close_card(),
                Screen::Project if self.from_all => self.enter_all(),
                Screen::Project | Screen::All => {}
                Screen::PastPlan(_) => self.go(Screen::Plans),
                Screen::Timeline(i) if i < self.last_plan() => self.go(Screen::PastPlan(i)),
                _ => self.go(Screen::Project),
            },
            _ if self.screen == Screen::Plans && (down || up) => {
                let last = self.last_plan();
                self.cursor = if down {
                    (self.cursor + 1).min(last)
                } else {
                    self.cursor.saturating_sub(1)
                };
            }
            _ if lists && (down || up) => {
                self.reconcile_selection();
                self.move_selection(if down { 1 } else { -1 });
            }
            KeyCode::PageDown | KeyCode::PageUp if lists => {
                self.reconcile_selection();
                let p = self.page();
                self.move_selection(if k.code == KeyCode::PageDown { p } else { -p });
            }
            KeyCode::PageDown
                if matches!(
                    self.screen,
                    Screen::Card(_)
                        | Screen::Question(_)
                        | Screen::Decision(_)
                        | Screen::Timeline(_)
                ) =>
            {
                self.scroll = (self.scroll + page).min(max);
            }
            KeyCode::PageUp
                if matches!(
                    self.screen,
                    Screen::Card(_)
                        | Screen::Question(_)
                        | Screen::Decision(_)
                        | Screen::Timeline(_)
                ) =>
            {
                self.scroll = self.scroll.saturating_sub(page);
            }
            KeyCode::Char('y') if self.screen == Screen::Project => {
                self.reconcile_selection();
                if let Some(Target::Question(q)) = self.selected {
                    self.reply(q, Some(RecallHow::Accept), None);
                }
            }
            KeyCode::Enter if matches!(self.screen, Screen::Project | Screen::PastPlan(_)) => {
                self.reconcile_selection();
                if let Some(t) = self.selected {
                    self.activate(t);
                }
            }
            KeyCode::Right if lists => {
                self.reconcile_selection();
                if let Some(t) = self.selected {
                    self.open_details(t);
                }
            }
            KeyCode::Tab if lists => self.cycle_focus(1),
            KeyCode::BackTab if lists => self.cycle_focus(-1),
            KeyCode::Enter if self.screen == Screen::Plans => {
                let i = self.cursor.min(self.last_plan());
                // The current plan opens as the live project screen.
                if i < self.last_plan() {
                    self.go(Screen::PastPlan(i));
                } else {
                    self.go(Screen::Project);
                }
            }
            KeyCode::Enter if matches!(self.screen, Screen::Decision(_)) => {
                // Only a task still in the plan: otherwise stay on the card.
                let task = match self.screen {
                    Screen::Decision(d) => self.card_plan().and_then(|p| dcard::task(p, d)),
                    _ => None,
                };
                if let Some(id) = task {
                    // The task card goes back to the list, not to the decision.
                    self.close_card();
                    self.open_task(id);
                }
            }
            _ if matches!(
                self.screen,
                Screen::Card(_) | Screen::Question(_) | Screen::Decision(_)
            ) && !(down || up) => {}
            _ if down => self.scroll = (self.scroll + 1).min(max),
            _ if up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Char('t') => {
                let i = match self.screen {
                    Screen::PastPlan(i) => i,
                    _ => self.last_plan(),
                };
                self.go(Screen::Timeline(i));
            }
            KeyCode::Char('p') => {
                self.go(Screen::Plans);
                self.cursor = self.last_plan();
            }
            KeyCode::Char('a') => self.enter_all(),
            KeyCode::Char('h') if matches!(self.screen, Screen::Project | Screen::PastPlan(_)) => {
                self.pending_only = !self.pending_only;
                self.reconcile_selection();
                self.follow();
            }
            _ => {}
        }
        false
    }
}

/// Does this mouse event do anything? Plain moves and drags do not.
fn mouse_changes_screen(kind: MouseEventKind) -> bool {
    matches!(
        kind,
        MouseEventKind::ScrollDown
            | MouseEventKind::ScrollUp
            | MouseEventKind::Down(MouseButton::Left)
            | MouseEventKind::Up(MouseButton::Left)
    )
}

/// Set by SIGTERM/SIGHUP: the loop then leaves normally, so the terminal is restored
/// (raw mode, alternate screen, mouse capture) instead of left in mouse mode.
static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" fn request_stop(_sig: libc::c_int) {
    STOP.store(true, std::sync::atomic::Ordering::SeqCst);
}

fn stop_signals() -> [libc::c_int; 2] {
    [libc::SIGTERM, libc::SIGHUP]
}

fn install_stop_handlers() {
    for sig in stop_signals() {
        // SAFETY: the handler only stores to an atomic, which is async-signal-safe.
        unsafe {
            libc::signal(sig, request_stop as *const () as libc::sighandler_t);
        }
    }
}

fn restore_stop_handlers() {
    for sig in stop_signals() {
        // SAFETY: back to the default action.
        unsafe {
            libc::signal(sig, libc::SIG_DFL);
        }
    }
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> std::io::Result<()> {
    let mut dirty = true;
    let mut last_draw = Instant::now();
    loop {
        if STOP.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(());
        }
        if dirty || redraw_due(last_draw, Instant::now()) {
            terminal.draw(|f| app.draw(f))?;
            dirty = false;
            last_draw = Instant::now();
        }
        if event::poll(POLL)? {
            match event::read()? {
                Event::Key(k) => {
                    let size = terminal.size()?;
                    if app.key(k, Rect::new(0, 0, size.width, size.height)) {
                        return Ok(());
                    }
                    dirty = true;
                }
                Event::Paste(text) => {
                    app.paste(&text);
                    dirty = true;
                }
                Event::Mouse(m) => {
                    let size = terminal.size()?;
                    app.mouse(m, Rect::new(0, 0, size.width, size.height));
                    // Mouse capture reports every move; only these change the screen.
                    dirty |= mouse_changes_screen(m.kind);
                }
                Event::Resize(..) => dirty = true,
                _ => {}
            }
        }
        // Held keys and resize streams must not starve the log refresh.
        if poll_due(app.last_poll, Instant::now()) {
            app.last_poll = Instant::now();
            if app.poll_log() {
                dirty = true;
            }
        }
    }
}

/// Open the viewer. The terminal is restored on every exit path, panics included.
pub fn run(start: Start, recent: usize) -> std::io::Result<()> {
    let mut app = App::new(start)?;
    app.recent = recent;
    let mut terminal = ratatui::init();
    // ratatui's panic hook restores the screen; mouse capture is ours to release too.
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = crossterm::execute!(
            std::io::stdout(),
            DisableMouseCapture,
            DisableBracketedPaste
        );
        previous(info);
    }));
    install_stop_handlers();
    let result = crossterm::execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste)
        .and_then(|()| event_loop(&mut terminal, &mut app));
    restore_stop_handlers();
    let _ = crossterm::execute!(
        std::io::stdout(),
        DisableMouseCapture,
        DisableBracketedPaste
    );
    ratatui::restore();
    result
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::format::parse_all;
    use crate::replay::replay;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use unicode_width::UnicodeWidthStr;

    const LOG: &str = include_str!("../../tests/fixtures/viewer.log");

    pub(crate) fn lines(buf: &Buffer) -> Vec<String> {
        let a = buf.area;
        (0..a.height)
            .map(|y| {
                let mut s = String::new();
                let mut skip = 0;
                for x in 0..a.width {
                    let sym = buf[(x, y)].symbol();
                    if skip > 0 {
                        skip -= 1;
                        continue;
                    }
                    skip = sym.width().saturating_sub(1);
                    s.push_str(sym);
                }
                s.trim_end().to_string()
            })
            .collect()
    }

    fn draw(log: &str, w: u16, h: u16, git_repo: bool) -> Vec<String> {
        draw_scroll(log, w, h, git_repo, 0)
    }

    fn draw_scroll(log: &str, w: u16, h: u16, git_repo: bool, scroll: u16) -> Vec<String> {
        let board = replay(&parse_all(log));
        let mut cache = HashMap::new();
        let dir = std::env::temp_dir();
        let delivery = delivery_for(board.current(), &dir, &mut cache);
        let v = ProjectView {
            name: "voxel",
            board: &board,
            plan: board.plans.len() - 1,
            delivery: &delivery,
            git_repo,
            now: "2026-12-10T15:12:03Z".parse().unwrap(),
            scrolls: [0, scroll, 0, 0],
            focus: Pane::Tasks,
            home: None,
            selected: None,
            notice: None,
            presence: None,
            pending_only: false,
            recent: 0,
        };
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| render_project(f, f.area(), &v)).unwrap();
        lines(t.backend().buffer())
    }

    /// A screen line without its window's borders and padding.
    fn bare(s: &str) -> &str {
        s.trim_matches(|c| "┃│ ".contains(c))
    }

    fn find<'a>(l: &'a [String], needle: &str) -> &'a String {
        l.iter()
            .find(|s| s.contains(needle))
            .unwrap_or_else(|| panic!("no line with {needle:?} in {l:#?}"))
    }

    fn ago_log() -> String {
        let d = "2026-12-08T12:00:00+00:00";
        format!(
            "# estado log v1\n{d} NEW_TASK 1 \"Alpha done\"\n{d} TASK_DONE 1\n\
{d} NEW_TASK 2 \"Beta failed\"\n{d} TASK_FAILED 2 \"x\"\n\
{d} NEW_TASK 3 \"Gamma cancelled\"\n{d} TASK_CANCELLED 3 \"x\"\n\
{d} NEW_TASK 4 \"Delta working\"\n{d} TASK_STARTED 4\n\
{d} NEW_TASK 5 \"Eps stalled\"\n{d} TASK_STARTED 5\n{d} TASK_STALLED 5 \"zz\"\n\
{d} NEW_TASK 6 \"Zeta defined\"\n\
{d} NEW_TASK 7 \"Eta reopened\"\n{d} TASK_DONE 7\n2026-12-09T12:00:00+00:00 TASK_PROGRESS 7 50% \"more\"\n"
        )
    }

    #[test]
    fn finished_rows_end_with_their_age_and_others_have_none() {
        let l = draw(&ago_log(), 60, 24, false);
        for (n, word) in [("Alpha", "2d ago"), ("Beta", "2d ago"), ("Gamma", "2d ago")] {
            let r = find(&l, n);
            assert!(bare(r).ends_with(word), "{r}");
        }
        for n in ["Delta", "Eps", "Zeta", "Eta"] {
            assert!(!find(&l, n).contains("ago"), "{}", find(&l, n));
        }
    }

    #[test]
    fn age_is_dropped_before_the_title_is_cut() {
        let log = ago_log();
        // "┃ ✅ 1 Alpha done ┃" is 19 cells wide; with " 2d ago" it needs 26.
        for w in 19..42u16 {
            let l = draw(&log, w, 24, false);
            for s in &l {
                assert!(s.width() <= w as usize, "{w}: {s}");
            }
            let r = find(&l, "Alpha");
            if r.contains("ago") {
                assert!(r.contains("Alpha done"), "{w}: {r}");
            }
            if w < 26 {
                assert!(!r.contains("ago"), "{w}: {r}");
            }
        }
        assert!(bare(find(&draw(&log, 26, 24, false), "Alpha")).ends_with("2d ago"));
    }

    #[test]
    fn project_screen_shows_questions_first_and_tree() {
        let l = draw(LOG, 80, 24, true);
        let pos = |n: &str| l.iter().position(|s| s.contains(n)).unwrap();
        assert!(pos("Open questions") < pos(" Tasks "), "{l:#?}");
        let q = find(&l, "Q5");
        assert!(q.contains("Keep old saves?"), "{q}");
        assert!(find(&l, "9.2").contains("ready to resume"));
        let t8 = find(&l, " 8 ");
        assert!(
            t8.contains("💾") && t8.contains("🌐") && t8.contains("🔀#41"),
            "{t8}"
        );
        let t91 = find(&l, "9.1");
        assert!(t91.contains("💾") && !t91.contains("🌐"), "{t91}");
        assert!(l[0].contains("estado · voxel"), "{}", l[0]);
        assert!(l.last().unwrap().contains("[t] timeline"));
        assert!(find(&l, "▶ resume:").contains("claude --resume"));
    }

    #[test]
    fn uncommitted_marker_only_in_git_repo() {
        let log = "# estado log v1\n2026-12-10T15:00:00+00:00 NEW_TASK 1 \"A\"\n2026-12-10T15:01:00+00:00 TASK_DONE 1 \"x\"\n";
        let l = draw(log, 80, 24, true);
        assert!(find(&l, " 1 ").contains("uncommitted"), "{l:#?}");
        let l = draw(log, 80, 24, false);
        assert!(!l.iter().any(|s| s.contains("uncommitted")), "{l:#?}");
    }

    #[test]
    fn narrow_terminal_does_not_panic() {
        draw(LOG, 30, 8, true);
        draw(LOG, 1, 1, true);
        let long = "x".repeat(200);
        let log = format!(
            "# estado log v1\n2026-12-10T15:00:00+00:00 NEW_TASK 1 \"{long}\"\n2026-12-10T15:01:00+00:00 OPEN_QUESTION Q1 1 \"{long}\"\n"
        );
        let l = draw(&log, 40, 12, true);
        assert!(l.iter().all(|s| s.width() <= 40), "{l:#?}");
        assert!(find(&l, "⬜ 1").contains('…'), "{l:#?}");
    }

    fn many_tasks_log(n: usize) -> String {
        let mut log = String::from("# estado log v1\n");
        for i in 1..=n {
            log.push_str(&format!(
                "2026-12-10T15:00:{i:02}+00:00 NEW_TASK {i} \"task number {i}\"\n"
            ));
        }
        log.push_str("2026-12-10T15:10:00+00:00 OPEN_QUESTION Q1 1 \"Pinned question?\"\n");
        log
    }

    #[test]
    fn open_questions_stay_pinned_when_scrolling() {
        let log = many_tasks_log(30);
        let l = draw_scroll(&log, 60, 14, true, 0);
        assert!(l.iter().any(|s| s.contains("Pinned question?")), "{l:#?}");
        let board = replay(&parse_all(&log));
        let delivery = HashMap::new();
        let v = ProjectView {
            name: "x",
            board: &board,
            plan: 0,
            delivery: &delivery,
            git_repo: true,
            now: "2026-12-10T15:12:03Z".parse().unwrap(),
            scrolls: [0; 4],
            focus: Pane::Tasks,
            home: None,
            selected: None,
            notice: None,
            presence: None,
            pending_only: false,
            recent: 0,
        };
        let max = pane_size(&v, Rect::new(0, 0, 60, 14), Pane::Tasks).1;
        assert!(max > 0);
        let l = draw_scroll(&log, 60, 14, true, max);
        assert!(l.iter().any(|s| s.contains("Open questions (1)")), "{l:#?}");
        assert!(l.iter().any(|s| s.contains("Pinned question?")), "{l:#?}");
        assert!(l.iter().any(|s| s.contains("task number 30")), "{l:#?}");
        assert!(!l.iter().any(|s| s.contains("task number 1 ")), "{l:#?}");
    }

    #[test]
    fn many_open_questions_scroll_in_their_window() {
        let mut log = String::from("# estado log v1\n2026-12-10T15:00:00+00:00 NEW_TASK 1 \"A\"\n");
        for q in 1..=10 {
            log.push_str(&format!(
                "2026-12-10T15:01:{q:02}+00:00 OPEN_QUESTION Q{q} 1 \"question {q}\"\n"
            ));
        }
        let l = draw(&log, 60, 12, false);
        // A quarter of 12 rows: the box shows one question and scrolls; Tasks keeps the rest.
        assert!(
            l.iter().any(|s| s.contains("Open questions (10)")),
            "{l:#?}"
        );
        assert!(l.iter().any(|s| s.contains("question 1")), "{l:#?}");
        assert!(!l.iter().any(|s| s.contains("question 2")), "{l:#?}");
        assert!(l.iter().any(|s| s.contains(" Tasks ")), "{l:#?}");
    }

    #[test]
    fn long_stall_reason_is_truncated_not_dropped() {
        let reason = "waiting for the upstream maintainers to release a fixed version";
        let log = format!(
            "# estado log v1\n2026-12-10T15:00:00+00:00 NEW_TASK 1 \"A rather long task title here\"\n2026-12-10T15:01:00+00:00 TASK_STALLED 1 \"{reason}\"\n"
        );
        let l = draw(&log, 50, 10, false);
        let r = find(&l, "A rather");
        assert!(r.width() <= 50, "{r}");
        assert!(r.contains("waiting") && bare(r).ends_with('…'), "{r}");
    }

    #[test]
    fn ids_are_padded_so_titles_align() {
        let mut log = String::from("# estado log v1\n");
        for i in 1..=10 {
            log.push_str(&format!(
                "2026-12-10T15:00:{i:02}+00:00 NEW_TASK {i} \"title{i}\"\n"
            ));
        }
        let l = draw(&log, 60, 20, false);
        let col = |needle: &str| {
            let s = find(&l, needle);
            s[..s.find(needle).unwrap()].width()
        };
        assert_eq!(col("title9"), col("title10"), "{l:#?}");
    }

    const TWO_PLANS: &str = "# estado log v1\n\
2026-12-10T15:00:00+00:00 NEW_TASK 1 \"oldtask\"\n\
2026-12-10T15:00:30+00:00 OPEN_QUESTION Q1 1 \"Left open?\"\n\
2026-12-10T15:01:00+00:00 CLEAN_TASKS \"fresh\"\n\
2026-12-10T15:03:00+00:00 NEW_TASK 2 \"newtask\"\n";

    fn app_with(log: &str) -> (tempfile::TempDir, App) {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join(".estado");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("log"), log).unwrap();
        let app = App::new(Start::Project(d.path().to_path_buf())).unwrap();
        (d, app)
    }

    fn press(app: &mut App, c: KeyCode) -> bool {
        app.key(
            KeyEvent::new(c, KeyModifiers::NONE),
            Rect::new(0, 0, 80, 20),
        )
    }

    fn screen_lines(app: &App) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(80, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        lines(t.backend().buffer())
    }

    #[test]
    fn key_flow_between_screens() {
        let (_d, mut app) = app_with(TWO_PLANS);
        assert_eq!(app.screen, Screen::Project);
        assert!(!press(&mut app, KeyCode::Char('p')));
        assert_eq!((app.screen, app.cursor), (Screen::Plans, 1));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.cursor, 1, "clamped at the last plan");
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.cursor, 0);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.cursor, 0, "clamped at the first plan");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::PastPlan(0));
        let l = screen_lines(&app);
        assert!(l.iter().any(|s| s.contains("oldtask")), "{l:#?}");
        assert!(!l.iter().any(|s| s.contains("newtask")), "{l:#?}");
        assert!(!press(&mut app, KeyCode::Esc));
        assert_eq!(app.screen, Screen::Plans);
        assert!(!press(&mut app, KeyCode::Esc));
        assert_eq!(app.screen, Screen::Project);
        press(&mut app, KeyCode::Char('t'));
        assert_eq!(app.screen, Screen::Timeline(1));
        let l = screen_lines(&app);
        assert!(l.iter().any(|s| s.contains("plan 2 timeline")), "{l:#?}");
        assert!(!press(&mut app, KeyCode::Esc));
        assert_eq!(app.screen, Screen::Project);
        assert!(
            !press(&mut app, KeyCode::Esc),
            "Esc on the top screen does nothing"
        );
        assert_eq!(app.screen, Screen::Project);
        assert!(press(&mut app, KeyCode::Char('q')), "only q quits");
    }

    #[test]
    fn header_marks_detail_mode_only_when_on() {
        let base = "# estado log v1\n2026-12-10T10:00:00+00:00 NEW_TASK 1 \"A\"\n";
        let off = draw(base, 80, 20, false);
        assert!(!off[0].contains("detail"), "{}", off[0]);
        let on = format!("{base}2026-12-10T10:01:00+00:00 DETAIL_ON\n");
        let l = draw(&on, 80, 20, false);
        assert!(l[0].contains("· detail"), "{}", l[0]);
        let l = draw(
            &format!("{on}2026-12-10T10:02:00+00:00 DETAIL_OFF\n"),
            80,
            20,
            false,
        );
        assert!(!l[0].contains("detail"), "{}", l[0]);
    }

    #[test]
    fn timeline_from_past_plan_shows_that_plan() {
        let (_d, mut app) = app_with(TWO_PLANS);
        press(&mut app, KeyCode::Char('p'));
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('t'));
        assert_eq!(app.screen, Screen::Timeline(0));
        let l = screen_lines(&app);
        assert!(l.iter().any(|s| s.contains("plan 1 timeline")), "{l:#?}");
        assert!(l.iter().any(|s| s.contains("oldtask")), "{l:#?}");
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::PastPlan(0));
    }

    #[test]
    fn enter_on_current_plan_opens_live_project() {
        let (_d, mut app) = app_with(TWO_PLANS);
        press(&mut app, KeyCode::Char('p'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Project);
    }

    #[test]
    fn past_plan_is_labeled_read_only() {
        let (_d, mut app) = app_with(TWO_PLANS);
        let live = screen_lines(&app);
        assert!(!live[0].contains("read-only"), "{live:#?}");
        assert!(live.last().unwrap().contains("[p] past plans"));
        press(&mut app, KeyCode::Char('p'));
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Enter);
        let l = screen_lines(&app);
        assert!(
            l[0].contains("estado · ") && l[0].contains("plan 1 (read-only)"),
            "{l:#?}"
        );
        assert!(
            l.iter()
                .any(|s| s.contains("Questions left open when this plan ended")),
            "{l:#?}"
        );
        assert!(!l.iter().any(|s| s.contains("❓ OPEN QUESTIONS")), "{l:#?}");
        let f = l.last().unwrap();
        assert!(
            f.contains("[Esc] back  [t] timeline  [h] hide done  [q] quit") && !f.contains("[a]"),
            "{f}"
        );
    }

    fn all_app() -> (tempfile::TempDir, tempfile::TempDir, App, Vec<PathBuf>) {
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let roots = super::super::all::tests::fixtures(work.path());
        for r in &roots {
            registry::add(home.path(), r).unwrap();
        }
        let app = App::new_with(Start::All, Some(home.path().to_path_buf())).unwrap();
        (home, work, app, roots)
    }

    #[test]
    fn forget_removes_missing_project() {
        let (home, _w, mut app, roots) = all_app();
        assert_eq!(app.screen, Screen::All);
        assert_eq!(app.rows.len(), 4);
        press(&mut app, KeyCode::Char('f'));
        assert_eq!(
            registry::list(home.path()).len(),
            4,
            "f on a live row does nothing"
        );
        for _ in 0..3 {
            press(&mut app, KeyCode::Char('j'));
        }
        assert!(app.rows[app.cursor].missing);
        press(&mut app, KeyCode::Char('f'));
        let left = registry::list(home.path());
        assert_eq!(left.len(), 3);
        assert!(!left.contains(&roots[0]), "D is forgotten");
        assert_eq!(app.rows.len(), 3);
        assert!(app.cursor < 3);
    }

    #[test]
    fn all_screen_esc_enter_and_a() {
        let (_h, _w, mut app, _r) = all_app();
        assert!(!press(&mut app, KeyCode::Esc), "Esc on All does nothing");
        assert_eq!(app.screen, Screen::All);
        let l = screen_lines(&app);
        assert!(l[1].contains("❓2") && l[1].contains('A'), "{l:#?}");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Project);
        assert_eq!(app.name, "A");
        assert!(!press(&mut app, KeyCode::Esc));
        assert_eq!(app.screen, Screen::All, "Esc returns to All");
        for _ in 0..3 {
            press(&mut app, KeyCode::Char('j'));
        }
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::All, "a missing project does not open");
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(app.screen, Screen::All);
        assert!(press(&mut app, KeyCode::Char('q')));
    }

    #[test]
    fn esc_back_to_all_keeps_your_place() {
        let (_h, _w, mut app, _r) = all_app();
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j'));
        let name = app.rows[2].name.clone();
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.name, name);
        press(&mut app, KeyCode::Esc);
        assert_eq!((app.screen, app.cursor), (Screen::All, 2));
        // [a] from a project starts on that project's row.
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(app.cursor, 1);
    }

    #[test]
    fn unreadable_project_shows_notice() {
        let (_h, w, mut app, _r) = all_app();
        // B is row 1; make its log a directory so loading fails after the summary succeeded.
        press(&mut app, KeyCode::Char('j'));
        let log = w.path().join("B/.estado/log");
        std::fs::remove_file(&log).unwrap();
        std::fs::create_dir(&log).unwrap();
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::All);
        let l = screen_lines(&app);
        assert!(l.last().unwrap().contains("cannot open B"), "{l:#?}");
        press(&mut app, KeyCode::Char('j'));
        assert!(app.notice.is_none());
    }

    #[test]
    fn a_from_a_project_opened_directly() {
        let (_d, mut app) = app_with(TWO_PLANS);
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(app.screen, Screen::All);
    }

    #[test]
    fn all_refresh_is_due_every_two_seconds() {
        let t0 = Instant::now();
        assert!(!all_due(t0, t0 + Duration::from_millis(1999)));
        assert!(all_due(t0, t0 + Duration::from_secs(2)));
    }

    #[test]
    fn redraw_due_every_minute() {
        let t0 = Instant::now();
        assert!(!redraw_due(t0, t0 + AGE_EVERY - Duration::from_millis(1)));
        assert!(redraw_due(t0, t0 + AGE_EVERY));
        assert!(!redraw_due(t0 + AGE_EVERY, t0));
    }

    #[test]
    fn poll_due_after_interval() {
        let t0 = Instant::now();
        assert!(!poll_due(t0, t0));
        assert!(!poll_due(t0, t0 + POLL - Duration::from_millis(1)));
        assert!(poll_due(t0, t0 + POLL));
        assert!(!poll_due(t0 + POLL, t0), "clock going backwards is not due");
    }

    #[test]
    fn delivery_detects_manual_push() {
        use std::process::Command;
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        let g = |dir: &Path, args: &[&str]| {
            let o = Command::new("git")
                .current_dir(dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args([
                    "-c",
                    "init.defaultBranch=main",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .args(args)
                .output()
                .unwrap();
            assert!(o.status.success(), "{args:?}");
            String::from_utf8_lossy(&o.stdout).trim().to_string()
        };
        let remote = base.join("remote.git");
        std::fs::create_dir(&remote).unwrap();
        g(&remote, &["init", "--bare"]);
        let work = base.join("work");
        g(&base, &["clone", remote.to_str().unwrap(), "work"]);
        std::fs::write(work.join("a"), "1").unwrap();
        g(&work, &["add", "."]);
        g(&work, &["commit", "-m", "one"]);
        let one = g(&work, &["rev-parse", "--short", "HEAD"]);
        g(&work, &["push", "origin", "HEAD:main"]);
        g(&work, &["fetch", "origin"]);
        std::fs::write(work.join("b"), "2").unwrap();
        g(&work, &["add", "."]);
        g(&work, &["commit", "-m", "two"]);
        let two = g(&work, &["rev-parse", "--short", "HEAD"]);
        let log = format!(
            "# estado log v1\n2026-12-10T15:00:00+00:00 NEW_TASK 1 \"A\"\n2026-12-10T15:00:01+00:00 NEW_TASK 2 \"B\"\n2026-12-10T15:00:02+00:00 TASK_COMMITTED 1 {one}\n2026-12-10T15:00:03+00:00 TASK_COMMITTED 2 {two}\n"
        );
        let board = replay(&parse_all(&log));
        let mut cache = HashMap::new();
        let del = delivery_for(board.current(), &work, &mut cache);
        let id = |n| TaskId::top(n);
        assert!(del[&id(1)].committed && del[&id(1)].on_remote);
        assert!(del[&id(2)].committed && !del[&id(2)].on_remote);
    }

    // ---- selection, mouse, recall ----

    const T: &str = "2026-01-01T10:00:0";
    const SEL_LOG: &str = "# estado log v1\n\
2026-01-01T10:00:00+00:00 NEW_TASK 1 \"alpha\"\n\
2026-01-01T10:00:01+00:00 NEW_TASK 2 \"beta\"\n\
2026-01-01T10:00:02+00:00 OPEN_QUESTION Q1 1 \"Keep it?\"\n\
2026-01-01T10:00:03+00:00 OPEN_QUESTION Q2 2 \"Drop it?\"\n\
2026-01-01T10:00:04+00:00 DECISION D1 Q2 2 \"chose beta\"\n";

    fn append(d: &tempfile::TempDir, text: &str) {
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(d.path().join(".estado/log"))
            .unwrap();
        f.write_all(text.as_bytes()).unwrap();
    }

    fn log_text(d: &tempfile::TempDir) -> String {
        std::fs::read_to_string(d.path().join(".estado/log")).unwrap()
    }

    fn recalled(d: &tempfile::TempDir) -> usize {
        log_text(d).matches("QUESTION_RECALLED").count()
    }

    fn button(app: &mut App, kind: MouseEventKind, x: u16, y: u16) {
        app.mouse(
            MouseEvent {
                kind,
                column: x,
                row: y,
                modifiers: KeyModifiers::NONE,
            },
            Rect::new(0, 0, 80, 20),
        );
    }

    fn mouse_down(app: &mut App, x: u16, y: u16) {
        button(app, MouseEventKind::Down(MouseButton::Left), x, y);
    }

    fn mouse_up(app: &mut App, x: u16, y: u16) {
        button(app, MouseEventKind::Up(MouseButton::Left), x, y);
    }

    fn click(app: &mut App, x: u16, y: u16) {
        mouse_down(app, x, y);
        mouse_up(app, x, y);
    }

    fn wheel(app: &mut App, kind: MouseEventKind) {
        app.mouse(
            MouseEvent {
                kind,
                column: 5,
                row: 5,
                modifiers: KeyModifiers::NONE,
            },
            Rect::new(0, 0, 80, 20),
        );
    }

    fn row_of(app: &App, needle: &str) -> u16 {
        screen_lines(app)
            .iter()
            .position(|s| s.contains(needle))
            .unwrap_or_else(|| panic!("no {needle:?}")) as u16
    }

    fn q(n: u32) -> Target {
        Target::Question(QId(n))
    }
    fn task(n: u32) -> Target {
        Target::Task(TaskId::top(n))
    }

    #[test]
    fn jk_move_inside_the_focused_window_and_stop_at_its_ends() {
        let (_d, mut app) = app_with(SEL_LOG);
        assert_eq!((app.selected, app.focus), (None, Pane::Tasks));
        let mut seen = Vec::new();
        for _ in 0..4 {
            press(&mut app, KeyCode::Char('j'));
            seen.push(app.selected.unwrap());
        }
        assert_eq!(
            seen,
            [task(1), task(2), task(2), task(2)],
            "Tasks has the focus"
        );
        press(&mut app, KeyCode::BackTab);
        assert_eq!(app.selected, Some(q(1)));
        for _ in 0..3 {
            press(&mut app, KeyCode::Char('j'));
        }
        assert_eq!(app.selected, Some(q(2)), "stops at the window's last line");
        for _ in 0..8 {
            press(&mut app, KeyCode::Up);
        }
        assert_eq!(app.selected, Some(q(1)), "stops at the first line");
    }

    #[test]
    fn scroll_follows_selection() {
        let (_d, mut app) = app_with(&many_tasks_log(30));
        let tasks = Pane::Tasks.index();
        assert_eq!(app.scrolls[tasks], 0);
        for _ in 0..25 {
            press(&mut app, KeyCode::Char('j'));
        }
        assert!(app.scrolls[tasks] > 0);
        let l = screen_lines(&app);
        assert!(l.iter().any(|s| s.contains("task number 25")), "{l:#?}");
        for _ in 0..30 {
            press(&mut app, KeyCode::Char('k'));
        }
        assert_eq!(app.scrolls[tasks], 0);
        assert_eq!(app.selected, Some(task(1)));
    }

    #[test]
    fn selected_line_is_highlighted() {
        let (_d, mut app) = app_with(SEL_LOG);
        press(&mut app, KeyCode::BackTab);
        let mut t = Terminal::new(TestBackend::new(80, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let y = row_of(&app, "Keep it?");
        let cell = &t.backend().buffer()[(3, y)];
        assert!(cell.modifier.contains(Modifier::REVERSED));
        let other = &t.backend().buffer()[(3, row_of(&app, "Drop it?"))];
        assert!(!other.modifier.contains(Modifier::REVERSED));
    }

    #[test]
    fn a_drag_selects_but_never_recalls() {
        let (d, mut app) = app_with(SEL_LOG);
        let y1 = row_of(&app, "Keep it?");
        let y2 = row_of(&app, "beta");
        // Down on the question, released on another line: no recall.
        mouse_down(&mut app, 4, y1);
        assert_eq!(app.selected, Some(q(1)), "the press still selects");
        mouse_up(&mut app, 4, y2);
        assert_eq!(recalled(&d), 0);
        // A release with no press of ours (the press was elsewhere) does nothing.
        mouse_up(&mut app, 4, y1);
        assert_eq!(recalled(&d), 0);
        // Down and up on the same line is a click: safely opens the question card without writing.
        click(&mut app, 4, y1);
        assert_eq!(app.screen, Screen::Question(QId(1)));
        assert_eq!(recalled(&d), 0);
    }

    #[test]
    fn only_clicks_and_wheel_redraw() {
        assert!(mouse_changes_screen(MouseEventKind::Down(
            MouseButton::Left
        )));
        assert!(mouse_changes_screen(MouseEventKind::Up(MouseButton::Left)));
        assert!(mouse_changes_screen(MouseEventKind::ScrollDown));
        assert!(mouse_changes_screen(MouseEventKind::ScrollUp));
        assert!(!mouse_changes_screen(MouseEventKind::Moved));
        assert!(!mouse_changes_screen(MouseEventKind::Drag(
            MouseButton::Left
        )));
    }

    #[test]
    fn sigterm_and_sighup_ask_the_loop_to_leave() {
        for sig in stop_signals() {
            STOP.store(false, std::sync::atomic::Ordering::SeqCst);
            install_stop_handlers();
            // SAFETY: raises a signal that now only sets a flag.
            unsafe {
                libc::raise(sig);
            }
            assert!(STOP.load(std::sync::atomic::Ordering::SeqCst), "{sig}");
            restore_stop_handlers();
        }
        STOP.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    #[test]
    fn click_activates_question_and_ignores_other_lines() {
        let (d, mut app) = app_with(SEL_LOG);
        // An agent is at work, so the notices say nothing about waiting.
        crate::presence::touch(d.path());
        app.refresh_presence();
        let empty = screen_lines(&app)
            .iter()
            .position(|s| s.starts_with('┃') && bare(s).is_empty())
            .expect("an empty row in the Tasks window") as u16;
        // The footer and points off the screen do nothing.
        for (x, y) in [(4, row_of(&app, "[enter]")), (200, 3), (4, 500)] {
            click(&mut app, x, y);
            assert_eq!(app.selected, None, "{x},{y}");
        }
        // A border or an empty row focuses its window and selects its first line in view;
        // it activates nothing.
        let y = row_of(&app, "Open questions");
        click(&mut app, 4, y);
        assert_eq!((app.focus, app.selected), (Pane::Questions, Some(q(1))));
        click(&mut app, 4, empty);
        assert_eq!((app.focus, app.selected), (Pane::Tasks, Some(task(1))));
        press(&mut app, KeyCode::Char('j'));
        click(&mut app, 4, empty);
        assert_eq!(
            app.selected,
            Some(task(2)),
            "a blank row of its own window keeps it"
        );
        assert_eq!((recalled(&d), app.screen), (0, Screen::Project));
        let y = row_of(&app, "Keep it?");
        click(&mut app, 4, y);
        assert_eq!((app.selected, app.focus), (Some(q(1)), Pane::Questions));
        assert_eq!(app.screen, Screen::Question(QId(1)));
        assert_eq!(recalled(&d), 0);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Project);
        // A click on a task selects it, focuses Tasks and opens the card; it writes nothing.
        let y = row_of(&app, "beta");
        click(&mut app, 4, y);
        assert_eq!((app.selected, recalled(&d)), (Some(task(2)), 0));
        assert_eq!(app.screen, Screen::Card(TaskId::top(2)));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.focus, Pane::Tasks);
    }

    #[test]
    fn decisions_open_their_card_and_events_their_task() {
        let (d, mut app) = app_with(SEL_LOG);
        app.recent = 5;
        let before = log_text(&d);
        let y = row_of(&app, "D1  chose beta");
        click(&mut app, 4, y);
        assert_eq!(app.screen, Screen::Decision(DId(1)));
        // Enter on the card opens the task it is about; Esc goes back to the list.
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Card(TaskId::top(2)));
        press(&mut app, KeyCode::Esc);
        assert_eq!(
            (app.screen, app.selected, app.focus),
            (
                Screen::Project,
                Some(Target::Decision(DId(1))),
                Pane::Decisions
            )
        );
        // In Recent, the newest event first: the decision, which opens its card.
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Pane::Recent);
        assert_eq!(app.selected, Some(Target::Event(4)));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Decision(DId(1)));
        press(&mut app, KeyCode::Left);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.screen,
            Screen::Card(TaskId::top(1)),
            "Q1 was asked about task 1"
        );
        assert_eq!(log_text(&d), before, "opening cards writes nothing");
        // A decision whose task was deleted: Enter stays on the card.
        let (_d3, mut app) = app_with(&format!("{SEL_LOG}{T}5+00:00 DELETE_TASK 2 \"oops\"\n"));
        let y = row_of(&app, "D1  chose beta");
        click(&mut app, 4, y);
        assert_eq!(app.screen, Screen::Decision(DId(1)));
        assert_eq!(screen_lines(&app).last().unwrap(), "[Esc] back  [q] quit");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Decision(DId(1)));
        // A decision with no task: its card, and Enter there stays put.
        let (_d2, mut app) = app_with(&format!("{SEL_LOG}{T}5+00:00 DECISION D2 \"general\"\n"));
        let y = row_of(&app, "D2  general");
        click(&mut app, 4, y);
        assert_eq!(app.screen, Screen::Decision(DId(2)));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Decision(DId(2)));
    }
    #[test]
    fn page_keys_move_a_window_height() {
        let (_d, mut app) = app_with(&many_tasks_log(30));
        press(&mut app, KeyCode::Char('j'));
        // 20 rows: the question's window takes 3, Tasks the other 15 (13 inside its borders).
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.selected, Some(task(14)));
        press(&mut app, KeyCode::PageDown);
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.selected, Some(task(30)), "stops at the last line");
        let l = screen_lines(&app);
        assert!(l.iter().any(|s| s.contains("task number 30")), "{l:#?}");
        press(&mut app, KeyCode::PageUp);
        assert_eq!(app.selected, Some(task(17)));
        // The card returns to the same place in the scrolled window.
        let scroll = app.scrolls[Pane::Tasks.index()];
        assert!(scroll > 0);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Card(TaskId::top(17)));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.scrolls[Pane::Tasks.index()], scroll);
        assert_eq!(app.selected, Some(task(17)));
    }

    #[test]
    fn wheel_scrolls_the_window_under_the_pointer() {
        let (_d, mut app) = app_with(&many_tasks_log(30));
        // Row 5 is inside the Tasks window (the question's window is rows 1-3).
        wheel(&mut app, MouseEventKind::ScrollDown);
        wheel(&mut app, MouseEventKind::ScrollDown);
        assert_eq!(app.scrolls[Pane::Tasks.index()], 2);
        assert_eq!(app.selected, None, "the wheel only scrolls");
        wheel(&mut app, MouseEventKind::ScrollUp);
        assert_eq!(app.scrolls[Pane::Tasks.index()], 1);
        let l = screen_lines(&app);
        assert!(l[5].contains("task number 2 "), "{l:#?}");
    }

    #[test]
    fn selection_survives_reload_that_shifts_lines() {
        let (d, mut app) = app_with(SEL_LOG);
        for _ in 0..4 {
            press(&mut app, KeyCode::Char('j'));
        }
        assert_eq!(app.selected, Some(task(2)));
        let before = row_of(&app, "beta");
        append(&d, &format!("{T}5+00:00 NEW_SUBTASK 1.1 \"inserted\"\n"));
        assert!(app.poll_log());
        assert_eq!(app.selected, Some(task(2)));
        assert_eq!(row_of(&app, "beta"), before + 1);
        // A click right after the shift lands on what is drawn now.
        let y = row_of(&app, "inserted");
        click(&mut app, 4, y);
        assert_eq!(app.selected, Some(Target::Task("1.1".parse().unwrap())));
    }

    #[test]
    fn vanished_selection_falls_back_to_nearest() {
        let (d, mut app) = app_with(SEL_LOG);
        press(&mut app, KeyCode::BackTab);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected, Some(q(2)));
        append(&d, &format!("{T}5+00:00 QUESTION_ANSWERED Q2 \"no\"\n"));
        app.poll_log();
        assert_eq!(
            app.selected,
            Some(q(1)),
            "the nearest line in the same window"
        );
        append(&d, &format!("{T}5+00:00 QUESTION_ANSWERED Q1 \"yes\"\n"));
        app.poll_log();
        assert_eq!(
            (app.selected, app.focus),
            (Some(task(1)), Pane::Tasks),
            "the Questions window is gone: Tasks takes the focus"
        );
        // Everything gone: nothing selected, nothing panics.
        append(&d, &format!("{T}6+00:00 CLEAN_TASKS \"fresh\"\n"));
        app.poll_log();
        assert_eq!(app.selected, None);
        press(&mut app, KeyCode::Enter);
        click(&mut app, 1, 1);
    }

    #[test]
    fn enter_on_open_question_writes_one_recall() {
        let (d, mut app) = app_with(SEL_LOG);
        // An agent is at work, so the notices say nothing about waiting.
        crate::presence::touch(d.path());
        app.refresh_presence();
        press(&mut app, KeyCode::BackTab);
        // First Enter safely opens the question card without writing anything.
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Question(QId(1)));
        assert_eq!(recalled(&d), 0);
        // Confirming inside the card sends the recall and returns to the project list.
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Project);
        assert_eq!(recalled(&d), 1);
        assert_eq!(app.notice.as_deref(), Some("Q1 queued for the agent"));
        let l = screen_lines(&app);
        assert!(find(&l, "Keep it?").contains('💬'), "{l:#?}");
        assert!(!find(&l, "Drop it?").contains('💬'), "{l:#?}");
        assert_eq!(l.last().unwrap(), "Q1 queued for the agent", "{l:#?}");
        // Recalling again: already pending, nothing more written.
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        assert_eq!(recalled(&d), 1);
        // Delivered: the marker goes away.
        append(&d, &format!("{T}9+00:00 QUESTION_DELIVERED Q1\n"));
        app.poll_log();
        press(&mut app, KeyCode::Char('j'));
        let l = screen_lines(&app);
        assert!(!l.iter().any(|s| s.contains('💬')), "{l:#?}");
        assert!(find(&l, "[enter] open").contains("[t] timeline"), "{l:#?}");
    }

    #[test]
    fn enter_on_question_answered_meanwhile_writes_nothing() {
        let (d, mut app) = app_with(SEL_LOG);
        press(&mut app, KeyCode::BackTab);
        append(&d, &format!("{T}5+00:00 QUESTION_ANSWERED Q1 \"yes\"\n"));
        let before = log_text(&d);
        // The viewer has not reloaded yet: its screen still shows Q1 open.
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Question(QId(1)));
        assert_eq!(log_text(&d), before);
        press(&mut app, KeyCode::Enter);
        assert_eq!(log_text(&d), before);
        assert_eq!(app.notice.as_deref(), Some("Q1 is no longer open"));
        let l = screen_lines(&app);
        assert!(l.last().unwrap().contains("no longer open"), "{l:#?}");
        assert!(!l.iter().any(|s| s.contains("Keep it?")), "{l:#?}");
    }

    #[test]
    fn past_plan_questions_are_not_recallable() {
        let (d, mut app) = app_with(TWO_PLANS);
        press(&mut app, KeyCode::Char('p'));
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::PastPlan(0));
        press(&mut app, KeyCode::BackTab);
        assert_eq!(app.selected, Some(q(1)));
        let before = log_text(&d);
        // Enter safely opens the read-only question card and writes nothing.
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Question(QId(1)));
        assert_eq!(log_text(&d), before);
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(log_text(&d), before);
        assert!(app.notice.as_deref().unwrap().contains("older plan"));
        assert_eq!(app.screen, Screen::PastPlan(0));
        let y = row_of(&app, "Left open?");
        click(&mut app, 4, y);
        assert_eq!(app.screen, Screen::Question(QId(1)));
        assert_eq!(log_text(&d), before);
    }

    #[test]
    fn enter_on_task_opens_card_and_esc_returns_with_selection_and_scroll() {
        let (d, mut app) = app_with(SEL_LOG);
        press(&mut app, KeyCode::Char('j'));
        let before = log_text(&d);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Card(TaskId::top(1)));
        let l = screen_lines(&app);
        assert!(l[0].starts_with("┌ 1 alpha"), "{l:#?}");
        assert!(l.last().unwrap().contains("[Esc/←] back"), "{l:#?}");
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Project);
        assert_eq!((app.selected, app.focus), (Some(task(1)), Pane::Tasks));
        assert_eq!(log_text(&d), before);
        // A click on a task opens it too.
        app.scroll = 0;
        let y = row_of(&app, "beta");
        click(&mut app, 4, y);
        assert_eq!(app.screen, Screen::Card(TaskId::top(2)));
    }

    #[test]
    fn past_plan_task_opens_card_and_esc_returns_to_that_plan() {
        let (_d, mut app) = app_with(TWO_PLANS);
        press(&mut app, KeyCode::Char('p'));
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected, Some(task(1)));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Card(TaskId::top(1)));
        assert!(screen_lines(&app)[0].starts_with("┌ 1 oldtask"));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::PastPlan(0));
        assert_eq!(app.selected, Some(task(1)));
    }

    #[test]
    fn recent_window_lists_latest_events_newest_first() {
        let (_d, mut app) = app_with(SEL_LOG);
        let l = screen_lines(&app);
        assert!(
            !l.iter().any(|s| s.contains(" Recent ")),
            "off with --recent 0: {l:#?}"
        );
        app.recent = 3;
        let l = screen_lines(&app);
        let h = l
            .iter()
            .position(|s| s.contains(" Recent "))
            .expect("Recent window");
        assert!(l[h + 1].contains("2  decided D1: chose beta"), "{l:#?}");
        assert!(l[h + 2].contains("2  asked Q2: Drop it?"), "{l:#?}");
        assert!(l[h + 3].contains("1  asked Q1: Keep it?"), "{l:#?}");
        assert!(l[h + 1].contains(" ago "), "{l:#?}");
        assert!(l[h + 4].starts_with('└'), "{l:#?}");
        assert!(l.last().unwrap().contains("[q] quit"), "{l:#?}");
    }

    #[test]
    fn recent_window_is_only_on_the_live_plan() {
        let (_d, mut app) = app_with(TWO_PLANS);
        app.recent = 10;
        let l = screen_lines(&app);
        let h = l
            .iter()
            .position(|s| s.contains(" Recent "))
            .expect("Recent window");
        assert!(l[h + 1].contains("2  created"), "{l:#?}");
        assert!(!l.iter().any(|s| s.contains("oldtask")), "{l:#?}");
        press(&mut app, KeyCode::Char('p'));
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::PastPlan(0));
        let l = screen_lines(&app);
        assert!(!l.iter().any(|s| s.contains(" Recent ")), "{l:#?}");
    }

    #[test]
    fn recent_window_takes_at_most_a_quarter_and_scrolls() {
        let mut log = String::from("# estado log v1\n");
        for i in 1..=14 {
            log.push_str(&format!(
                "2026-01-01T10:00:{i:02}+00:00 NEW_TASK {i} \"task{i}\"\n"
            ));
        }
        let (_d, mut app) = app_with(&log);
        app.recent = 10;
        let l = screen_lines(&app);
        let h = l
            .iter()
            .position(|s| s.contains(" Recent "))
            .expect("Recent window");
        // 20 rows: a quarter is 5, the borders and 3 events.
        assert_eq!(l.len() - 1 - h, 5, "{l:#?}");
        assert!(l[h + 1].contains("14  created"), "{l:#?}");
        assert!(l[h + 3].contains("12  created"), "{l:#?}");
        // Focused, it scrolls inside its window.
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.focus, Pane::Recent);
        for _ in 0..5 {
            press(&mut app, KeyCode::Char('j'));
        }
        let l = screen_lines(&app);
        assert!(l[h + 3].contains("9  created"), "{l:#?}");
        // The task list kept the rest.
        let t = l.iter().position(|s| s.contains(" Tasks ")).unwrap();
        assert_eq!(h - t, 13, "{l:#?}");
    }

    #[test]
    fn small_screens_keep_room_for_the_tasks() {
        let mut log = String::from("# estado log v1\n");
        for i in 1..=14 {
            log.push_str(&format!(
                "2026-01-01T10:00:{i:02}+00:00 NEW_TASK {i} \"task{i}\"\n"
            ));
        }
        for i in 1..=12 {
            log.push_str(&format!(
                "2026-01-01T10:01:{i:02}+00:00 OPEN_QUESTION Q{i} 1 \"question {i}?\"\n"
            ));
        }
        let (_d, mut app) = app_with(&log);
        app.recent = 10;
        for h in [6u16, 8, 10, 12, 14] {
            let mut t = Terminal::new(TestBackend::new(60, h)).unwrap();
            t.draw(|f| app.draw(f)).unwrap();
            let l = lines(t.backend().buffer());
            let top = l.iter().position(|s| s.contains(" Tasks ")).expect("Tasks");
            assert!(l[top + 1].contains("task1"), "{h}: {l:#?}");
            assert!(l[top + 2].contains("task2") || h < 8, "{h}: {l:#?}");
        }
    }

    #[test]
    fn title_row_shows_the_project_description_dim() {
        let log = "# estado log v1\n\
2026-12-10T10:00:00+00:00 NEW_TASK 1 \"alpha\"\n\
2026-12-10T10:01:00+00:00 PROJECT_ABOUT \"A voxel RPG for the family\"\n";
        let (_d, app) = app_with(log);
        let mut t = Terminal::new(TestBackend::new(80, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer();
        let l = lines(buf);
        let at = l[0]
            .find(" · A voxel RPG for the family")
            .expect("description");
        assert!(l[0].starts_with("estado · "), "{l:#?}");
        assert!(l[0].ends_with("0/1"), "the progress bar stays: {l:#?}");
        let x = l[0][..at].width() as u16 + 3;
        assert_eq!(buf[(x, 0)].fg, Color::DarkGray);
        assert!(buf[(0, 0)].modifier.contains(Modifier::BOLD));
        // A narrow window cuts the description, not the bar.
        let mut t = Terminal::new(TestBackend::new(40, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let l = lines(t.backend().buffer());
        assert!(l[0].contains('…') && l[0].ends_with("0/1"), "{l:#?}");
    }

    #[test]
    fn title_row_uses_display_name_and_updates_on_reload() {
        let log = "# estado log v1\n\
2026-12-10T10:00:00+00:00 NEW_TASK 1 \"alpha\"\n\
2026-12-10T10:01:00+00:00 PROJECT_NAME \"PF rewrite\"\n";
        let (d, mut app) = app_with(log);
        let mut t = Terminal::new(TestBackend::new(80, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let l = lines(t.backend().buffer());
        assert!(l[0].starts_with("estado · PF rewrite"), "{l:#?}");

        // Appending a newer PROJECT_NAME updates the title on reload.
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(d.path().join(".estado/log"))
            .unwrap();
        use std::io::Write;
        writeln!(f, "2026-12-10T10:02:00+00:00 PROJECT_NAME \"PF v2\"").unwrap();
        app.reload_board();
        t.draw(|f| app.draw(f)).unwrap();
        let l = lines(t.backend().buffer());
        assert!(l[0].starts_with("estado · PF v2"), "{l:#?}");
    }

    #[test]
    fn r_key_renames_the_project_inline() {
        let (d, mut app) = app_with(SEL_LOG);
        press(&mut app, KeyCode::Char('r'));
        assert!(matches!(
            app.compose,
            Some(Compose {
                kind: ComposeKind::Rename,
                ..
            })
        ));
        // Replace the pre-filled folder name with "PF rewrite".
        app.compose.as_mut().unwrap().text = "PF rewrite".to_string();
        press(&mut app, KeyCode::Enter);
        assert!(app.compose.is_none());
        assert_eq!(app.name, "PF rewrite");
        assert!(log_text(&d).contains("PROJECT_NAME \"PF rewrite\""));
    }

    #[test]
    fn task_rows_show_priority_in_color() {
        let log = "# estado log v1\n\
2026-12-10T10:00:00+00:00 NEW_TASK 1 \"Ship fix\"\n\
2026-12-10T10:01:00+00:00 TASK_PRIORITY 1 P0\n";
        let (_d, app) = app_with(log);
        let mut t = Terminal::new(TestBackend::new(80, 14)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let l = lines(t.backend().buffer());
        assert!(l.iter().any(|row| row.contains("1 P0 Ship fix")), "{l:#?}");
    }

    #[test]
    fn tab_moves_through_the_windows_and_back() {
        let (d, mut app) = app_with(SEL_LOG);
        app.recent = 5;
        let before = log_text(&d);
        assert_eq!(app.focus, Pane::Tasks);
        let mut seen = Vec::new();
        for _ in 0..4 {
            press(&mut app, KeyCode::Tab);
            seen.push((app.focus, app.selected));
        }
        assert_eq!(
            seen,
            [
                (Pane::Decisions, Some(Target::Decision(DId(1)))),
                (Pane::Recent, Some(Target::Event(4))),
                (Pane::Questions, Some(q(1))),
                (Pane::Tasks, Some(task(1))),
            ]
        );
        press(&mut app, KeyCode::BackTab);
        assert_eq!((app.focus, app.selected), (Pane::Questions, Some(q(1))));
        assert_eq!(app.screen, Screen::Project);
        assert_eq!(log_text(&d), before, "Tab only moves the focus");
        // The focused window has the heavy border.
        let l = screen_lines(&app);
        assert!(find(&l, "Open questions").starts_with('┏'), "{l:#?}");
        assert!(find(&l, " Tasks ").starts_with('┌'), "{l:#?}");
        assert!(footer_text(false, false, 100).contains("[tab] window"));
        // On a card Tab does nothing.
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Card(TaskId::top(1)));
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.screen, Screen::Card(TaskId::top(1)));
    }

    #[test]
    fn tab_with_one_list_goes_to_its_first_item() {
        let (_d, mut app) = app_with(TWO_PLANS);
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.selected, Some(task(2)));
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.selected, Some(task(2)));
    }

    #[test]
    fn a_click_on_a_border_or_empty_row_focuses_that_window_for_good() {
        let (_d, mut app) = app_with(SEL_LOG);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected, Some(task(1)));
        let y = row_of(&app, "Decisions (1)");
        click(&mut app, 4, y);
        assert_eq!(
            (app.focus, app.selected),
            (Pane::Decisions, Some(Target::Decision(DId(1))))
        );
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(
            app.focus,
            Pane::Decisions,
            "a key does not send the focus back"
        );
        assert_eq!(app.screen, Screen::Project);
    }

    #[test]
    fn a_reload_keeps_a_visible_selection_in_view() {
        let (d, mut app) = app_with(&many_tasks_log(30));
        // 20 rows, one question: Tasks shows 13 lines. Select the last one in view.
        for _ in 0..13 {
            press(&mut app, KeyCode::Char('j'));
        }
        assert_eq!(app.selected, Some(task(13)));
        let row = |app: &App| {
            screen_lines(app)
                .iter()
                .position(|s| s.contains("task number 13 "))
        };
        assert!(row(&app).is_some());
        let mut more = String::new();
        for q in 2..=4 {
            more.push_str(&format!(
                "2026-12-10T15:11:0{q}+00:00 OPEN_QUESTION Q{q} 1 \"more {q}?\"\n"
            ));
        }
        append(&d, &more);
        assert!(app.poll_log());
        assert_eq!(app.selected, Some(task(13)));
        assert!(row(&app).is_some(), "{:#?}", screen_lines(&app));
        // A selection the wheel scrolled away from stays where the user left the view.
        for _ in 0..10 {
            wheel(&mut app, MouseEventKind::ScrollDown);
        }
        let scroll = app.scrolls[Pane::Tasks.index()];
        append(&d, "2026-12-10T15:12:00+00:00 TASK_STARTED 30\n");
        assert!(app.poll_log());
        assert_eq!(app.scrolls[Pane::Tasks.index()], scroll);
    }

    #[test]
    fn stored_scrolls_shrink_with_their_window() {
        let mut log = String::from("# estado log v1\n2026-12-10T15:00:00+00:00 NEW_TASK 1 \"A\"\n");
        for q in 1..=10 {
            log.push_str(&format!(
                "2026-12-10T15:01:{q:02}+00:00 OPEN_QUESTION Q{q} 1 \"question {q}\"\n"
            ));
        }
        let (d, mut app) = app_with(&log);
        press(&mut app, KeyCode::BackTab);
        for _ in 0..9 {
            press(&mut app, KeyCode::Char('j'));
        }
        assert!(app.scrolls[Pane::Questions.index()] > 1);
        let mut gone = String::new();
        for q in 1..=6 {
            gone.push_str(&format!(
                "2026-12-10T15:02:0{q}+00:00 QUESTION_ANSWERED Q{q} \"ok\"\n"
            ));
        }
        append(&d, &gone);
        app.poll_log();
        let v = app.project_view().unwrap();
        let max = pane_size(&v, app.area, Pane::Questions).1;
        assert!(app.scrolls[Pane::Questions.index()] <= max);
    }

    #[test]
    fn a_tasks_window_too_short_for_a_line_is_not_drawn() {
        let log = format!("{SEL_LOG}{T}5+00:00 SESSION claude abc\n");
        let (_d, app) = app_with(&log);
        let mut t = Terminal::new(TestBackend::new(80, 5)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let l = lines(t.backend().buffer());
        assert!(!l.iter().any(|s| s.contains(" Tasks ")), "{l:#?}");
    }

    fn pick_log() -> String {
        format!(
            "{SEL_LOG}{T}5+00:00 QUESTION_PICK Q1 95% \"keep\"\n\
{T}5+00:00 QUESTION_PICK Q2 60% \"drop\"\n\
{T}5+00:00 QUESTION_OPTION Q2 \"keep\"\n\
{T}5+00:00 QUESTION_OPTION Q2 \"drop\"\n\
{T}5+00:00 QUESTION_PRIORITY Q2 P0\n"
        )
    }

    #[test]
    fn question_rows_show_priority_pick_and_how_sure() {
        let (_d, app) = app_with(&pick_log());
        let mut t = Terminal::new(TestBackend::new(80, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let buf = t.backend().buffer();
        let l = lines(buf);
        let q2 = l.iter().position(|s| s.contains("Drop it?")).unwrap();
        let q1 = l.iter().position(|s| s.contains("Keep it?")).unwrap();
        assert!(q2 < q1, "P0 first: {l:#?}");
        assert!(l[q2].contains("P0 Q2  Drop it? → drop"), "{l:#?}");
        assert!(l[q2].contains("60% · task 2 · "), "{l:#?}");
        assert!(
            l[q1].contains("Q1  Keep it? → keep") && l[q1].contains("95% · task 1"),
            "{l:#?}"
        );
        let col = |row: usize, needle: &str| {
            let x = l[row][..l[row].find(needle).unwrap()].width() as u16;
            buf[(x, row as u16)].fg
        };
        assert_eq!(col(q2, "P0"), Color::Red);
        assert_eq!(col(q2, "60%"), Color::Yellow);
        assert_eq!(col(q1, "95%"), Color::Green);
        assert_eq!(col(q2, "drop"), Color::DarkGray);
    }

    #[test]
    fn enter_opens_question_safely_and_y_quick_accepts_pick() {
        let (d, mut app) = app_with(&pick_log());
        // An agent is at work, so the notices say nothing about waiting.
        crate::presence::touch(d.path());
        app.refresh_presence();
        press(&mut app, KeyCode::BackTab);
        assert_eq!(app.selected, Some(q(2)), "P0 first");
        let before = log_text(&d);
        // Enter safely opens the question card instead of silently firing a recall/accept.
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Question(QId(2)));
        assert_eq!(log_text(&d), before);
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Project);
        // Move to Q1 (95% sure) and press `y` to quick-accept from the project screen.
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected, Some(q(1)));
        press(&mut app, KeyCode::Char('y'));
        assert!(
            log_text(&d).ends_with("QUESTION_RECALLED Q1 accept \"keep\"\n"),
            "y quick-accepts the pick"
        );
        assert_eq!(
            app.notice.as_deref(),
            Some("Q1: pick accepted; sent to the agent")
        );
    }

    #[test]
    fn right_arrow_opens_the_question_card_and_its_keys_reply() {
        let (d, mut app) = app_with(&pick_log());
        press(&mut app, KeyCode::BackTab);
        let before = log_text(&d);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.screen, Screen::Question(QId(2)));
        let l = screen_lines(&app);
        assert!(
            l[0].starts_with("┌ Q2 P0 ") && l[0].contains("60% sure"),
            "{l:#?}"
        );
        // Back writes nothing.
        press(&mut app, KeyCode::Left);
        assert_eq!((app.screen, app.selected), (Screen::Project, Some(q(2))));
        assert_eq!(log_text(&d), before);
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Char('2'));
        assert_eq!(app.screen, Screen::Project);
        assert!(log_text(&d).ends_with("QUESTION_RECALLED Q2 option \"2. drop\"\n"));
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Char('n'));
        assert!(log_text(&d).ends_with("QUESTION_RECALLED Q2 reject \"drop\"\n"));
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Char('9'));
        assert_eq!(app.screen, Screen::Project);
        assert!(
            app.notice.as_deref().unwrap().contains("2 options"),
            "{:?}",
            app.notice
        );
        // On a task, → opens its card.
        press(&mut app, KeyCode::Tab);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.screen, Screen::Card(TaskId::top(1)));
    }

    #[test]
    fn arrows_move_the_question_card_menu_and_enter_sends() {
        let (d, mut app) = app_with(&pick_log());
        press(&mut app, KeyCode::BackTab);
        assert_eq!(app.selected, Some(q(2)));
        // The highlight starts on the pick, option 2.
        press(&mut app, KeyCode::Right);
        let l = screen_lines(&app);
        assert!(
            l.iter().any(|s| s.contains("▸ 2  drop  ← my pick")),
            "{l:#?}"
        );
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Up);
        let l = screen_lines(&app);
        assert!(
            l.iter().any(|s| s.contains("▸ 1  keep")),
            "stops at the top: {l:#?}"
        );
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Project);
        assert!(log_text(&d).ends_with("QUESTION_RECALLED Q2 option \"1. keep\"\n"));
        // Options, accept, reject: two down from the pick is "Reject my pick".
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        assert!(log_text(&d).ends_with("QUESTION_RECALLED Q2 reject \"drop\"\n"));
        // The last item asks again; the highlight stops there.
        press(&mut app, KeyCode::Right);
        for _ in 0..10 {
            press(&mut app, KeyCode::Down);
        }
        press(&mut app, KeyCode::Enter);
        assert!(log_text(&d).ends_with("QUESTION_RECALLED Q2\n"));
        // No options: the highlight starts on accepting the pick.
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.selected, Some(q(1)));
        press(&mut app, KeyCode::Right);
        press(&mut app, KeyCode::Enter);
        assert!(log_text(&d).ends_with("QUESTION_RECALLED Q1 accept \"keep\"\n"));
    }

    #[test]
    fn a_past_plan_question_card_sends_nothing() {
        let (d, mut app) = app_with(TWO_PLANS);
        press(&mut app, KeyCode::Char('p'));
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::BackTab);
        let before = log_text(&d);
        press(&mut app, KeyCode::Right);
        assert_eq!(app.screen, Screen::Question(QId(1)));
        assert_eq!(screen_lines(&app).last().unwrap(), "[Esc] back  [q] quit");
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(log_text(&d), before);
        assert!(app.notice.as_deref().unwrap().contains("older plan"));
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            press(app, KeyCode::Char(c));
        }
    }

    #[test]
    fn m_opens_the_compose_box_and_enter_sends() {
        let (d, mut app) = app_with(SEL_LOG);
        crate::presence::touch(d.path());
        app.refresh_presence();
        press(&mut app, KeyCode::Char('m'));
        assert!(app.compose.is_some(), "compose box open");
        let l = screen_lines(&app);
        assert!(
            l.iter().any(|s| s.contains("Message to the agent")),
            "{l:#?}"
        );
        type_text(&mut app, "Add tests");
        press(&mut app, KeyCode::Enter);
        assert!(app.compose.is_none());
        assert!(log_text(&d).ends_with("MESSAGE M1 \"Add tests\"\n"));
        assert_eq!(
            app.notice.as_deref(),
            Some("M1 sent; the agent reads it when it has a chance")
        );
    }

    #[test]
    fn esc_cancels_and_blank_text_sends_nothing() {
        let (d, mut app) = app_with(SEL_LOG);
        let before = log_text(&d);
        press(&mut app, KeyCode::Char('m'));
        type_text(&mut app, "never mind");
        press(&mut app, KeyCode::Esc);
        assert!(app.compose.is_none());
        press(&mut app, KeyCode::Char('m'));
        type_text(&mut app, "  ");
        press(&mut app, KeyCode::Enter);
        assert!(app.compose.is_some(), "blank text keeps the box open");
        press(&mut app, KeyCode::Backspace);
        press(&mut app, KeyCode::Backspace);
        assert_eq!(app.compose.as_ref().unwrap().text, "");
        assert_eq!(log_text(&d), before);
    }

    #[test]
    fn compose_is_only_on_the_live_project_screen() {
        let (_d, mut app) = app_with(TWO_PLANS);
        press(&mut app, KeyCode::Char('p'));
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::PastPlan(0));
        press(&mut app, KeyCode::Char('m'));
        assert!(app.compose.is_none());
        press(&mut app, KeyCode::Char('a'));
        assert_eq!(app.screen, Screen::All);
        press(&mut app, KeyCode::Char('m'));
        assert!(app.compose.is_none());
    }

    #[test]
    fn typing_in_the_box_does_not_trigger_screen_keys() {
        let (_d, mut app) = app_with(SEL_LOG);
        press(&mut app, KeyCode::Char('m'));
        for c in ['q', 't', 'h', 'a', 'p', 'j'] {
            assert!(!press(&mut app, KeyCode::Char(c)), "{c} must not quit");
        }
        assert_eq!(app.screen, Screen::Project);
        assert_eq!(app.compose.as_ref().unwrap().text, "qthapj");
        assert!(!app.pending_only);
    }

    #[test]
    fn title_row_says_whether_an_agent_is_there() {
        let (d, mut app) = app_with(SEL_LOG);
        assert!(
            screen_lines(&app)[0].contains("· no agent"),
            "{:#?}",
            screen_lines(&app)
        );
        crate::presence::touch(d.path());
        app.refresh_presence();
        assert!(
            screen_lines(&app)[0].contains("· agent active"),
            "{:#?}",
            screen_lines(&app)
        );
    }

    #[test]
    fn when_no_agent_runs_the_notice_says_it_waits() {
        let (_d, mut app) = app_with(SEL_LOG);
        press(&mut app, KeyCode::Char('m'));
        type_text(&mut app, "Later");
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.notice.as_deref(),
            Some("M1 saved; no agent is running, the next session reads it")
        );
    }

    #[test]
    fn question_replies_say_so_too() {
        let (_d, mut app) = app_with(SEL_LOG);
        press(&mut app, KeyCode::BackTab);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Enter);
        assert!(
            app.notice
                .as_deref()
                .unwrap()
                .ends_with("; no agent is running, the next session reads it"),
            "{:?}",
            app.notice
        );
    }

    #[test]
    fn compose_tab_cycles_active_agent_recipients_and_sends_directed_message() {
        let log = format!(
            "# estado log v1\n\
             {T}0+00:00 AGENT_JOIN agy-fox antigravity sky push s1 \"/p\"\n\
             {T}1+00:00 AGENT_JOIN codex-owl codex amber pull s2 \"/p\"\n\
             {T}2+00:00 NEW_TASK 1 \"Ship feature\"\n"
        );
        let (d, mut app) = app_with(&log);
        press(&mut app, KeyCode::Char('m'));
        let l = screen_lines(&app);
        assert!(
            l.iter().any(|s| s.contains("Message to @agy-fox (push)")),
            "{l:#?}"
        );
        assert!(l.last().unwrap().contains("[Tab] recipient"), "{l:#?}");
        press(&mut app, KeyCode::Tab);
        let l = screen_lines(&app);
        assert!(
            l.iter().any(|s| s.contains("Message to @codex-owl (pull)")),
            "{l:#?}"
        );
        type_text(&mut app, "Check tests");
        press(&mut app, KeyCode::Enter);
        assert!(app.compose.is_none());
        assert!(
            log_text(&d).ends_with("MESSAGE M1 @codex-owl \"Check tests\"\n"),
            "{}",
            log_text(&d)
        );
    }

    #[test]
    fn messages_show_in_recent() {
        let (d, mut app) = app_with(SEL_LOG);
        app.recent = 5;
        press(&mut app, KeyCode::Char('m'));
        type_text(&mut app, "Add tests");
        press(&mut app, KeyCode::Enter);
        let l = screen_lines(&app);
        assert!(l.iter().any(|s| s.contains("you: Add tests")), "{l:#?}");
        append(&d, &format!("{T}9+00:00 MESSAGE_DELIVERED M1\n"));
        app.poll_log();
        let l = screen_lines(&app);
        assert!(
            l.iter().any(|s| s.contains("M1 reached the agent")),
            "{l:#?}"
        );
        append(&d, &format!("{T}9+00:00 MESSAGE_REPLY M1 \"On it\"\n"));
        app.poll_log();
        let l = screen_lines(&app);
        assert!(
            l.iter().any(|s| s.contains("agent replied to M1: On it")),
            "{l:#?}"
        );
    }

    #[test]
    fn the_mouse_does_nothing_while_the_compose_box_is_open() {
        let (d, mut app) = app_with(SEL_LOG);
        let before = log_text(&d);
        press(&mut app, KeyCode::Char('m'));
        let y = row_of(&app, "Keep it?");
        click(&mut app, 4, y);
        let y = row_of(&app, "beta");
        click(&mut app, 4, y);
        assert_eq!(app.screen, Screen::Project);
        assert!(app.compose.is_some());
        assert_eq!(log_text(&d), before);
    }

    #[test]
    fn a_paste_goes_into_the_box_as_one_line_and_is_ignored_elsewhere() {
        let (d, mut app) = app_with(SEL_LOG);
        let before = log_text(&d);
        app.paste("quit\nagain");
        assert_eq!((app.screen, app.compose.is_none()), (Screen::Project, true));
        press(&mut app, KeyCode::Char('m'));
        app.paste("first line\nagain q");
        assert_eq!(app.compose.as_ref().unwrap().text, "first line again q");
        assert_eq!(log_text(&d), before);
    }

    #[test]
    fn left_arrow_goes_back_like_esc() {
        let (_d, mut app) = app_with(TWO_PLANS);
        press(&mut app, KeyCode::Char('p'));
        press(&mut app, KeyCode::Char('k'));
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Card(TaskId::top(1)));
        assert!(screen_lines(&app).last().unwrap().contains("[Esc/←] back"));
        assert!(!press(&mut app, KeyCode::Left));
        assert_eq!(app.screen, Screen::PastPlan(0), "card back to its list");
        assert_eq!(app.selected, Some(task(1)));
        assert!(!press(&mut app, KeyCode::Left));
        assert_eq!(app.screen, Screen::Plans);
        assert!(!press(&mut app, KeyCode::Left));
        assert_eq!(app.screen, Screen::Project);
        assert!(!press(&mut app, KeyCode::Left), "top screen does nothing");
        assert_eq!(app.screen, Screen::Project);
    }

    #[test]
    fn card_survives_the_task_vanishing_and_tiny_terminals() {
        let (_d, mut app) = app_with(SEL_LOG);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        append(&_d, &format!("{T}6+00:00 DELETE_TASK 1\n"));
        app.poll_log();
        assert!(screen_lines(&app)[1].contains("no longer in this plan"));
        let tiny = Rect::new(0, 0, 3, 2);
        app.key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), tiny);
        let mut t = Terminal::new(TestBackend::new(3, 2)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let mut t = Terminal::new(TestBackend::new(1, 1)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Project);
    }

    fn long_log() -> String {
        let mut log = String::from(SEL_LOG);
        for i in 0..40 {
            log.push_str(&format!(
                "2026-01-01T10:{:02}:00+00:00 TASK_PROGRESS 1 {}% \"step {i}\"\n",
                i + 1,
                i
            ));
        }
        log
    }

    #[test]
    fn card_scrolls_with_j_and_k_and_clamps_after_a_reload() {
        let (d, mut app) = app_with(&long_log());
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.screen, Screen::Card(TaskId::top(1)));
        assert_eq!(app.scroll, 0);
        let top = screen_lines(&app);
        assert!(top.iter().any(|l| l.contains("step 0")), "{top:#?}");
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Down);
        assert_eq!(app.scroll, 2);
        press(&mut app, KeyCode::Char('k'));
        assert_eq!(app.scroll, 1);
        // A page is the 20-row screen less the title and footer rows and the borders.
        press(&mut app, KeyCode::PageDown);
        assert_eq!(app.scroll, 17);
        press(&mut app, KeyCode::PageUp);
        press(&mut app, KeyCode::PageUp);
        assert_eq!(app.scroll, 0);
        for _ in 0..200 {
            press(&mut app, KeyCode::Char('j'));
        }
        assert!(app.scroll > 20);
        let end = screen_lines(&app);
        assert!(end.iter().any(|l| l.contains("created")), "{end:#?}");
        // The card shrinks (the task is deleted): scroll is clamped at once.
        append(&d, &format!("{T}9+00:00 DELETE_TASK 1\n"));
        assert!(app.poll_log());
        assert_eq!(app.scroll, 0);
    }

    #[test]
    fn click_on_the_card_does_not_reach_rows_underneath() {
        let (d, mut app) = app_with(SEL_LOG);
        let y = row_of(&app, "alpha");
        click(&mut app, 4, y);
        assert_eq!(app.screen, Screen::Card(TaskId::top(1)));
        let before = log_text(&d);
        for y in 0..20 {
            for x in [1, 4, 30] {
                click(&mut app, x, y);
            }
        }
        assert_eq!(app.screen, Screen::Card(TaskId::top(1)));
        assert_eq!(log_text(&d), before);
    }

    #[test]
    fn card_stays_on_its_plan_when_a_new_plan_appears() {
        let (d, mut app) = app_with(SEL_LOG);
        let y = row_of(&app, "alpha");
        click(&mut app, 4, y);
        append(
            &d,
            &format!("{T}5+00:00 CLEAN_TASKS \"fresh\"\n{T}6+00:00 NEW_TASK 1 \"gamma\"\n"),
        );
        assert!(app.poll_log());
        assert_eq!(app.board.plans.len(), 2);
        let l = screen_lines(&app);
        assert!(l[0].contains("1 alpha"), "{l:#?}");
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Project);
        assert!(screen_lines(&app).iter().any(|l| l.contains("gamma")));
    }

    #[test]
    fn selection_resets_between_screens() {
        let (_d, mut app) = app_with(SEL_LOG);
        press(&mut app, KeyCode::Char('j'));
        press(&mut app, KeyCode::Char('t'));
        assert_eq!(app.selected, None);
        press(&mut app, KeyCode::Char('j'));
        assert_eq!(app.screen, Screen::Timeline(0));
    }

    #[test]
    fn tiny_terminal_clicks_and_keys_do_not_panic() {
        let (_d, mut app) = app_with(SEL_LOG);
        let tiny = Rect::new(0, 0, 3, 2);
        app.key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE), tiny);
        app.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), tiny);
        app.mouse(
            MouseEvent {
                kind: MouseEventKind::Down(MouseButton::Left),
                column: 1,
                row: 1,
                modifiers: KeyModifiers::NONE,
            },
            Rect::new(0, 0, 0, 0),
        );
    }

    const PEND_LOG: &str = "# estado log v1\n\
2026-01-01T10:00:00+00:00 NEW_TASK 1 \"donep\"\n\
2026-01-01T10:00:01+00:00 NEW_SUBTASK 1.1 \"donesub\"\n\
2026-01-01T10:00:02+00:00 SUBTASK_DONE 1.1 \"ok\"\n\
2026-01-01T10:00:03+00:00 TASK_DONE 1 \"ok\"\n\
2026-01-01T10:00:04+00:00 NEW_TASK 2 \"mixedp\"\n\
2026-01-01T10:00:05+00:00 NEW_SUBTASK 2.1 \"pendsub\"\n\
2026-01-01T10:00:06+00:00 NEW_SUBTASK 2.2 \"donesub2\"\n\
2026-01-01T10:00:07+00:00 SUBTASK_DONE 2.2 \"ok\"\n\
2026-01-01T10:00:08+00:00 TASK_DONE 2 \"ok\"\n\
2026-01-01T10:00:09+00:00 NEW_TASK 3 \"failedt\"\n\
2026-01-01T10:00:10+00:00 TASK_FAILED 3 \"boom\"\n\
2026-01-01T10:00:11+00:00 NEW_TASK 4 \"stalledt\"\n\
2026-01-01T10:00:12+00:00 TASK_STALLED 4 \"stuck\"\n\
2026-01-01T10:00:13+00:00 NEW_TASK 5 \"busyt\"\n\
2026-01-01T10:00:14+00:00 TASK_PROGRESS 5 30% \"half\"\n\
2026-01-01T10:00:15+00:00 NEW_TASK 6 \"definedt\"\n\
2026-01-01T10:00:16+00:00 NEW_TASK 7 \"cancelledt\"\n\
2026-01-01T10:00:17+00:00 TASK_CANCELLED 7 \"no\"\n\
2026-01-01T10:00:18+00:00 NEW_TASK 8 \"donet\"\n\
2026-01-01T10:00:19+00:00 TASK_DONE 8 \"ok\"\n";

    fn has(app: &App, needle: &str) -> bool {
        screen_lines(app).iter().any(|s| s.contains(needle))
    }

    #[test]
    fn h_shows_only_pending_and_failed_and_toggles_back() {
        let (_d, mut app) = app_with(PEND_LOG);
        let all = screen_lines(&app);
        assert!(all.iter().any(|s| s.contains(" Tasks ")));
        for n in [
            "donep",
            "donesub",
            "mixedp",
            "donesub2",
            "donet",
            "cancelledt",
        ] {
            assert!(has(&app, n), "{n}");
        }
        press(&mut app, KeyCode::Char('h'));
        let l = screen_lines(&app);
        for n in [
            "mixedp", "pendsub", "failedt", "stalledt", "busyt", "definedt",
        ] {
            assert!(has(&app, n), "{n} in {l:#?}");
        }
        for n in ["donep", "donesub", "donesub2", "donet", "cancelledt"] {
            assert!(!has(&app, n), "{n} in {l:#?}");
        }
        assert!(has(&app, "Tasks (pending only · 5 hidden)"), "{l:#?}");
        // the overall count and the footer are unchanged / switched
        assert!(l[0].contains("/"), "{l:#?}");
        assert!(l.last().unwrap().contains("[h] show all"), "{l:#?}");
        press(&mut app, KeyCode::Char('h'));
        assert_eq!(screen_lines(&app), all);
        assert!(all.last().unwrap().contains("[h] hide done"), "{all:#?}");
    }

    #[test]
    fn pending_mode_keeps_the_overall_count() {
        let (_d, mut app) = app_with(PEND_LOG);
        let before = screen_lines(&app)[0].clone();
        press(&mut app, KeyCode::Char('h'));
        assert_eq!(screen_lines(&app)[0], before);
    }

    #[test]
    fn narrow_footer_still_has_the_h_key() {
        let (_d, app) = app_with(PEND_LOG);
        let mut t = Terminal::new(TestBackend::new(70, 20)).unwrap();
        t.draw(|f| app.draw(f)).unwrap();
        let l = lines(t.backend().buffer());
        assert!(l.last().unwrap().contains("[h] hide done"), "{l:#?}");
    }

    #[test]
    fn selection_on_a_task_that_gets_hidden_moves_to_a_visible_one() {
        let (_d, mut app) = app_with(PEND_LOG);
        app.select(Target::Task(TaskId::top(8)));
        press(&mut app, KeyCode::Char('h'));
        // Task 8 was the last row; the nearest visible target is the last one left.
        assert_eq!(app.selected, Some(task(6)));
    }

    #[test]
    fn click_in_pending_mode_hits_the_filtered_row() {
        let (_d, mut app) = app_with(PEND_LOG);
        press(&mut app, KeyCode::Char('h'));
        let y = row_of(&app, "failedt");
        click(&mut app, 6, y);
        assert_eq!(app.screen, Screen::Card(TaskId::top(3)));
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, Screen::Project);
        assert!(app.pending_only);
        assert!(!has(&app, "donet"));
    }

    #[test]
    fn mode_survives_timeline_and_back() {
        let (_d, mut app) = app_with(PEND_LOG);
        press(&mut app, KeyCode::Char('h'));
        press(&mut app, KeyCode::Char('t'));
        press(&mut app, KeyCode::Char('h'));
        assert!(app.pending_only, "h does nothing on the timeline");
        press(&mut app, KeyCode::Esc);
        assert!(app.pending_only);
        assert!(!has(&app, "donet"));
    }

    #[test]
    fn past_plan_footer_and_filter() {
        let log = "# estado log v1\n\
2026-12-10T15:00:00+00:00 NEW_TASK 1 \"olddone\"\n\
2026-12-10T15:00:10+00:00 TASK_DONE 1 \"ok\"\n\
2026-12-10T15:00:20+00:00 NEW_TASK 2 \"oldopen\"\n\
2026-12-10T15:01:00+00:00 CLEAN_TASKS \"fresh\"\n\
2026-12-10T15:03:00+00:00 NEW_TASK 1 \"newtask\"\n";
        let (_d, mut app) = app_with(log);
        press(&mut app, KeyCode::Char('p'));
        press(&mut app, KeyCode::Up);
        press(&mut app, KeyCode::Enter);
        assert!(matches!(app.screen, Screen::PastPlan(_)));
        assert!(has(&app, "[h] hide done"));
        assert!(has(&app, "olddone") && has(&app, "oldopen"));
        press(&mut app, KeyCode::Char('h'));
        assert!(has(&app, "[h] show all"));
        assert!(!has(&app, "olddone"), "{:#?}", screen_lines(&app));
        assert!(has(&app, "oldopen"));
        assert!(has(&app, "Tasks (pending only · 1 hidden)"));
    }

    #[test]
    fn footer_never_loses_quit_where_it_fitted_before() {
        let old_long = "[enter] open  [t] timeline  [p] past plans  [a] all  [q] quit";
        let old_short = "[enter] open  [t] timeline  [p] past  [a] all  [q] quit";
        let old_past = "[enter] open  [Esc] back  [t] timeline  [q] quit";
        for pending in [false, true] {
            for w in 40..=120usize {
                let f = footer_text(false, pending, w);
                assert!(f.width() <= w, "{w}: {f}");
                let old = if w >= 62 { old_long } else { old_short };
                if old.width() <= w {
                    assert!(f.ends_with("[q] quit"), "{w} pending={pending}: {f}");
                    assert!(f.contains("[h]") || w < 65, "{w}: {f}");
                }
                let p = footer_text(true, pending, w);
                assert!(p.width() <= w, "{w}: {p}");
                if old_past.width() <= w {
                    assert!(p.ends_with("[q] quit"), "{w} pending={pending}: {p}");
                }
            }
        }
        // Wide windows show the full hint.
        assert!(footer_text(false, false, 80).contains("[h] hide done"));
        assert!(footer_text(false, true, 80).contains("[h] show all"));
    }
}
