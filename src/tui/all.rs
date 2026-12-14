//! The all-projects screen: one row per registered project, open questions first.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use unicode_width::UnicodeWidthStr;

use super::glyphs::{ago, bar, fit};
pub use crate::summary::{ProjectSummary, sort, sort_by_activity, summarize};

const HEAD: Style = Style::new().add_modifier(Modifier::BOLD);
const DIM: Style = Style::new().fg(Color::DarkGray);
const SELECTED: Style = Style::new().add_modifier(Modifier::REVERSED);
const NAME_MAX: usize = 24;

fn pad(s: &str, width: usize) -> String {
    format!("{s}{}", " ".repeat(width.saturating_sub(s.width())))
}

fn q_cell(n: usize) -> String {
    if n > 0 {
        format!("❓{n}")
    } else {
        String::new()
    }
}

fn row_text(r: &ProjectSummary, q_w: usize, name_w: usize, now: jiff::Timestamp) -> String {
    let q = pad(&q_cell(r.open_q), q_w);
    let name = pad(&fit(&r.name, NAME_MAX), name_w);
    if r.missing {
        return format!("{q}{name}  (missing — f to forget)");
    }
    let mut s = format!(
        "{q}{name}  {} {}/{}",
        bar(r.done, r.total, 10),
        r.done,
        r.total
    );
    let mut flags = Vec::new();
    if r.active > 0 {
        flags.push(format!("🔄{}", r.active));
    }
    if r.stalled > 0 {
        flags.push(format!("⏳{}", r.stalled));
    }
    if !flags.is_empty() {
        s.push_str(&format!("  {}", flags.join(" ")));
    }
    if let Some(t) = r.last {
        s.push_str(&format!("  {}", ago(t, now)));
    }
    if let Some(p) = r.presence {
        s.push_str(&format!("  {}", p.label()));
    }
    s
}

/// The first entry to draw so the selected entry, all of its lines when they fit, is on
/// screen; `heights` are the entries' line counts.
fn first_visible(heights: &[usize], selected: usize, height: usize) -> usize {
    let sel = selected.min(heights.len().saturating_sub(1));
    let mut start = 0;
    while start < sel && heights[start..=sel].iter().sum::<usize>() > height {
        start += 1;
    }
    start
}

pub fn render_all(
    f: &mut Frame,
    area: Rect,
    rows: &[ProjectSummary],
    selected: usize,
    now: jiff::Timestamp,
) {
    render_all_with(f, area, rows, selected, now, None);
}

/// Like `render_all`; a `notice` replaces the footer.
pub fn render_all_with(
    f: &mut Frame,
    area: Rect,
    rows: &[ProjectSummary],
    selected: usize,
    now: jiff::Timestamp,
    notice: Option<&str>,
) {
    render_all_sorted(f, area, rows, selected, now, notice, false);
}

/// Like `render_all_with`, with a `by_activity` flag reflecting the active sort mode.
pub fn render_all_sorted(
    f: &mut Frame,
    area: Rect,
    rows: &[ProjectSummary],
    selected: usize,
    now: jiff::Timestamp,
    notice: Option<&str>,
    by_activity: bool,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let w = area.width as usize;
    let parts = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .split(area);
    let title = if by_activity {
        "estado · all projects (latest activity)"
    } else {
        "estado · all projects"
    };
    f.render_widget(Paragraph::new(Line::styled(fit(title, w), HEAD)), parts[0]);
    let name_w = rows
        .iter()
        .map(|r| r.name.width().min(NAME_MAX))
        .max()
        .unwrap_or(0);
    // The question column fits the widest count plus one space.
    let q_w = rows
        .iter()
        .map(|r| q_cell(r.open_q).width())
        .max()
        .filter(|w| *w > 0)
        .map_or(0, |w| w + 1);
    let h = parts[1].height as usize;
    let lines: Vec<Line> = if rows.is_empty() {
        vec![Line::styled(
            fit("No projects yet — run `estado init` in a project.", w),
            DIM,
        )]
    } else {
        // Descriptions start under the project names.
        let indent = " ".repeat(q_w + 2);
        let entries: Vec<Vec<Line>> = rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let text = fit(&row_text(r, q_w, name_w, now), w);
                let first = if i == selected {
                    let st = if r.open_q > 0 {
                        SELECTED.patch(HEAD)
                    } else {
                        SELECTED
                    };
                    Line::styled(pad(&text, w), st)
                } else if r.open_q > 0 {
                    Line::styled(text, HEAD)
                } else if r.missing {
                    Line::styled(text, DIM)
                } else {
                    Line::raw(text)
                };
                let mut entry = vec![first];
                if let Some(a) = &r.about {
                    let text = fit(&format!("{indent}{a}"), w);
                    entry.push(if i == selected {
                        Line::styled(pad(&text, w), SELECTED.patch(DIM))
                    } else {
                        Line::styled(text, DIM)
                    });
                }
                entry
            })
            .collect();
        let heights: Vec<usize> = entries.iter().map(Vec::len).collect();
        entries
            .into_iter()
            .skip(first_visible(&heights, selected, h))
            .flatten()
            .take(h)
            .collect()
    };
    f.render_widget(Paragraph::new(lines), parts[1]);
    let footer = if by_activity {
        "[Enter] open  [j/k] select  [s] questions first  [f] forget missing  [q] quit"
    } else {
        "[Enter] open  [j/k] select  [s] latest activity  [f] forget missing  [q] quit"
    };
    let line = match notice {
        Some(n) => Line::styled(fit(n, w), Style::new().fg(Color::Red)),
        None => Line::styled(fit(footer, w), DIM),
    };
    f.render_widget(Paragraph::new(line), parts[2]);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::path::{Path, PathBuf};

    pub fn project(parent: &Path, name: &str, log: Option<&str>) -> PathBuf {
        let root = parent.join(name);
        std::fs::create_dir_all(root.join(".estado")).unwrap();
        if let Some(l) = log {
            std::fs::write(root.join(".estado/log"), format!("# estado log v1\n{l}")).unwrap();
        } else {
            std::fs::remove_dir_all(root.join(".estado")).unwrap();
        }
        root
    }

    pub const A: &str = "2026-12-10T14:00:00+00:00 NEW_TASK 1 \"t\"\n\
2026-12-10T14:30:00+00:00 TASK_STARTED 1\n\
2026-12-10T14:40:00+00:00 OPEN_QUESTION Q1 1 \"one?\"\n\
2026-12-10T15:00:00+00:00 OPEN_QUESTION Q2 1 \"two?\"\n";
    pub const B: &str = "2026-12-10T15:10:00+00:00 NEW_TASK 1 \"t\"\n";
    pub const C: &str = "2026-12-10T14:00:00+00:00 NEW_TASK 1 \"t\"\n";

    pub fn fixtures(parent: &Path) -> Vec<PathBuf> {
        vec![
            project(parent, "D", None),
            project(parent, "C", Some(C)),
            project(parent, "B", Some(B)),
            project(parent, "A", Some(A)),
        ]
    }

    fn sorted(parent: &Path) -> Vec<ProjectSummary> {
        let mut rows: Vec<_> = fixtures(parent).iter().map(|r| summarize(r)).collect();
        sort(&mut rows);
        rows
    }

    #[test]
    fn summarize_and_sort() {
        let d = tempfile::tempdir().unwrap();
        let rows = sorted(d.path());
        let names: Vec<_> = rows.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, ["A", "B", "C", "D"]);
        assert_eq!(rows[0].open_q, 2);
        assert_eq!((rows[0].active, rows[0].stalled), (1, 0));
        assert!(rows[3].missing && !rows[0].missing);
    }

    #[test]
    fn description_shows_dim_under_its_project() {
        let d = tempfile::tempdir().unwrap();
        let about = "2026-12-10T15:20:00+00:00 PROJECT_ABOUT \"A voxel RPG for the family\"\n";
        let b = project(d.path(), "B", Some(&format!("{B}{about}")));
        let c = project(d.path(), "C", Some(C));
        let mut rows = vec![summarize(&b), summarize(&c)];
        sort(&mut rows);
        assert_eq!(rows[0].about.as_deref(), Some("A voxel RPG for the family"));
        assert_eq!(rows[1].about, None);
        let now: jiff::Timestamp = "2026-12-10T15:30:00Z".parse().unwrap();
        let mut t = Terminal::new(TestBackend::new(80, 6)).unwrap();
        t.draw(|f| render_all(f, f.area(), &rows, 1, now)).unwrap();
        let buf = t.backend().buffer();
        let l = super::super::project::tests::lines(buf);
        assert!(l[1].starts_with("B "), "{l:#?}");
        assert_eq!(l[2], "  A voxel RPG for the family", "{l:#?}");
        assert_eq!(buf[(2, 2)].fg, Color::DarkGray);
        assert!(l[3].starts_with("C "), "C has no description line: {l:#?}");
        assert!(l[4].is_empty(), "{l:#?}");
    }

    #[test]
    fn display_name_overrides_folder_name_in_all_projects() {
        let d = tempfile::tempdir().unwrap();
        let named = "2026-12-10T15:20:00+00:00 PROJECT_NAME \"PF rewrite\"\n";
        let b = project(
            d.path(),
            "pf-rewrite-scratchpad",
            Some(&format!("{B}{named}")),
        );
        let c = project(d.path(), "C", Some(C));
        let mut rows = vec![summarize(&b), summarize(&c)];
        sort(&mut rows);
        assert_eq!(rows[0].name, "PF rewrite");
        assert_eq!(rows[1].name, "C");
        let now: jiff::Timestamp = "2026-12-10T15:30:00Z".parse().unwrap();
        let mut t = Terminal::new(TestBackend::new(80, 6)).unwrap();
        t.draw(|f| render_all(f, f.area(), &rows, 0, now)).unwrap();
        let l = super::super::project::tests::lines(t.backend().buffer());
        assert!(l[1].starts_with("PF rewrite "), "{l:#?}");
        assert!(l[2].starts_with("C "), "{l:#?}");
    }

    #[test]
    fn selection_keeps_two_line_entries_in_view() {
        let d = tempfile::tempdir().unwrap();
        let rows: Vec<_> = (0..6)
            .map(|i| {
                let log = format!(
                    "2026-12-10T15:0{i}:00+00:00 NEW_TASK 1 \"t\"\n\
2026-12-10T15:0{i}:30+00:00 PROJECT_ABOUT \"about p{i}\"\n"
                );
                summarize(&project(d.path(), &format!("p{i}"), Some(&log)))
            })
            .collect();
        let now: jiff::Timestamp = "2026-12-10T15:30:00Z".parse().unwrap();
        // 7 rows: title, 5 list rows, footer. The last entry needs both its lines.
        let mut t = Terminal::new(TestBackend::new(60, 7)).unwrap();
        t.draw(|f| render_all(f, f.area(), &rows, 5, now)).unwrap();
        let l = super::super::project::tests::lines(t.backend().buffer());
        // p3's two lines would not fit with p4 and p5, so the list starts at p4.
        assert!(l[1].starts_with("p4 ") && l[2] == "  about p4", "{l:#?}");
        assert!(l[3].starts_with("p5 "), "{l:#?}");
        assert_eq!(l[4], "  about p5", "{l:#?}");
    }

    #[test]
    fn rows_say_whether_an_agent_is_there() {
        let d = tempfile::tempdir().unwrap();
        let b = project(d.path(), "B", Some(B));
        let c = project(d.path(), "C", Some(C));
        crate::presence::touch(&c);
        let rows = vec![summarize(&b), summarize(&c)];
        assert_eq!(rows[0].presence, Some(crate::presence::Presence::Absent));
        let now: jiff::Timestamp = "2026-12-10T15:30:00Z".parse().unwrap();
        let mut t = Terminal::new(TestBackend::new(80, 6)).unwrap();
        t.draw(|f| render_all(f, f.area(), &rows, 0, now)).unwrap();
        let l = super::super::project::tests::lines(t.backend().buffer());
        assert!(
            l[1].starts_with("B ") && l[1].ends_with("no agent"),
            "{l:#?}"
        );
        assert!(
            l[2].starts_with("C ") && l[2].ends_with("agent active"),
            "{l:#?}"
        );
    }

    #[test]
    fn all_row_layout() {
        let d = tempfile::tempdir().unwrap();
        let rows = sorted(d.path());
        let now: jiff::Timestamp = "2026-12-10T15:30:00Z".parse().unwrap();
        let mut t = Terminal::new(TestBackend::new(80, 10)).unwrap();
        t.draw(|f| render_all(f, f.area(), &rows, 0, now)).unwrap();
        let l = super::super::project::tests::lines(t.backend().buffer());
        let a = l.iter().find(|s| s.contains("❓2")).expect("A row");
        assert!(
            a.contains('A') && a.contains("🔄1") && a.contains("ago"),
            "{a}"
        );
        assert!(!a.contains('⏳'), "zero counts are omitted: {a}");
        let d_row = l.iter().find(|s| s.contains("(missing")).expect("D row");
        assert!(
            d_row.contains('D') && d_row.contains("f to forget"),
            "{d_row}"
        );
        // Column order: question count, name, bar, done/total, counts, age.
        let at = |needle: &str| {
            a.find(needle)
                .unwrap_or_else(|| panic!("{needle:?} in {a}"))
        };
        let cols = [
            at("❓2"),
            at("A "),
            at("░░░"),
            at("0/1"),
            at("🔄1"),
            at("ago"),
        ];
        assert!(cols.windows(2).all(|p| p[0] < p[1]), "{a}");
        let ia = l.iter().position(|s| s.contains("❓2")).unwrap();
        let id = l.iter().position(|s| s.contains("(missing")).unwrap();
        assert!(ia < id);
    }

    #[test]
    fn sort_by_activity_puts_most_recent_before_older_open_questions() {
        let d = tempfile::tempdir().unwrap();
        let mut rows: Vec<_> = fixtures(d.path()).iter().map(|p| summarize(p)).collect();
        sort(&mut rows);
        assert_eq!(
            rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            vec!["A", "B", "C", "D"]
        );
        sort_by_activity(&mut rows);
        assert_eq!(
            rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            vec!["B", "A", "C", "D"]
        );
    }
}
