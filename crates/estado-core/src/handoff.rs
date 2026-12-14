//! `estado handoff [ID]`: a Markdown brief another agent can read to pick up the work.
//! Plain text, names only (no icons), stable order. Pure: the board in, a string out.

use crate::event::{Event, Stall};
use crate::ids::TaskId;
use crate::replay::{Board, Plan, QState, Status, Task};

type Ts = jiff::Timestamp;

/// True when `id` names a live task of the current plan.
pub fn exists(board: &Board, id: TaskId) -> bool {
    board.current().task(id).is_some()
}

fn state_name(s: Status) -> &'static str {
    match s {
        Status::Defined => "DEFINED",
        Status::InProgress => "IN_PROGRESS",
        Status::Stalled => "STALLED",
        Status::Done => "DONE",
        Status::Failed => "FAILED",
        Status::Cancelled => "CANCELLED",
    }
}

/// Local date and time, e.g. `2026-12-10 15:12`.
fn when(at: Ts, tz: &jiff::tz::TimeZone) -> String {
    at.to_zoned_datetime(tz.clone())
        .strftime("%Y-%m-%d %H:%M")
        .to_string()
}

fn quote(s: &str) -> String {
    serde_json::to_string(s).expect("string serializes")
}

/// Reconstructed history is marked, like the viewer does.
fn recon(plan: &Plan, f: impl Fn(&Event) -> bool) -> &'static str {
    let hit = plan
        .timeline
        .iter()
        .any(|t| t.reconstructed && t.event.as_ref().is_some_and(&f));
    if hit { " (reconstructed)" } else { "" }
}

/// Free-form user text in a fenced block whose fence is longer than any backtick run
/// inside it, so the text can never close the block or add structure to the brief.
fn fenced(text: &str, out: &mut Vec<String>) {
    let (mut run, mut longest) = (0usize, 0usize);
    for c in text.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat((longest + 1).max(3));
    out.push(fence.clone());
    out.push(text.to_string());
    out.push(fence);
    out.push(String::new());
}

fn task_block(plan: &Plan, t: &Task, detail: bool, tz: &jiff::tz::TimeZone, out: &mut Vec<String>) {
    let level = if t.id.is_sub() { "####" } else { "###" };
    let prio = t.priority.map_or(String::new(), |p| format!(" [P{p}]"));
    let mut head = format!(
        "{level} {} {}{prio} - {}",
        t.id,
        quote(&t.title),
        state_name(t.status)
    );
    if let Some(p) = plan.pct(t.id) {
        head.push_str(&format!(" {p}%"));
    }
    head.push_str(recon(
        plan,
        |e| matches!(e, Event::NewTask { id, .. } if *id == t.id),
    ));
    out.push(head);
    out.push(String::new());

    let mut facts = Vec::new();
    if let Some(o) = &t.owner {
        facts.push(format!("- Claimed by: @{o}"));
    }
    if let Some(offer) = &t.offered_to {
        let note = offer
            .note
            .as_deref()
            .map(|n| format!(" ({})", quote(n)))
            .unwrap_or_default();
        facts.push(format!(
            "- Offered by @{} to @{}{note}",
            offer.from, offer.to
        ));
    }
    if let Some(m) = &t.msg {
        let mark = recon(
            plan,
            |e| matches!(e, Event::Progress { id, msg, .. } if *id == t.id && msg == m),
        );
        facts.push(format!("- Last progress: {}{mark}", quote(m)));
    }
    if let Some(s) = &t.slow {
        facts.push(format!("- Slow because: {}", quote(s)));
    }
    match &t.stall {
        Some(Stall::Question(q)) if t.status == Status::Stalled => {
            let st = match plan.questions.get(q).map(|x| &x.state) {
                Some(QState::Answered(a)) => format!("answered {}, ready to resume", quote(a)),
                Some(QState::Retired(a)) => format!("retired {}, ready to resume", quote(a)),
                _ => "still open".to_string(),
            };
            facts.push(format!("- Stalled on {q} ({st})"));
        }
        Some(Stall::Text(r)) if t.status == Status::Stalled => {
            facts.push(format!("- Stalled: {}", quote(r)));
        }
        _ => {}
    }
    if !t.commits.is_empty() {
        facts.push(format!("- Commits: {}", t.commits.join(", ")));
    } else if t.no_commit {
        facts.push("- No commit needed for this work".to_string());
    }
    if let Some(p) = &t.pushed {
        facts.push(format!("- Pushed: {p}"));
    }
    if let Some(p) = &t.pr {
        facts.push(format!("- PR: {p}"));
    }
    if !facts.is_empty() {
        out.extend(facts);
        out.push(String::new());
    }

    match &t.description {
        Some(d) => {
            let mark = recon(
                plan,
                |e| matches!(e, Event::Described { id, text } if *id == t.id && text == d),
            );
            out.push(format!("**Description**{mark}"));
            out.push(String::new());
            fenced(d, out);
        }
        None if detail => {
            out.push("**Description**: none recorded.".to_string());
            out.push(String::new());
        }
        None => {}
    }

    if let Some(((at, text), earlier)) = t.context.split_last() {
        let mark = recon(
            plan,
            |e| matches!(e, Event::Context { id, text: x } if *id == t.id && x == text),
        );
        out.push(format!("**Latest context** ({}){mark}", when(*at, tz)));
        out.push(String::new());
        fenced(text, out);
        if !earlier.is_empty() {
            out.push("**Earlier context** (oldest first)".to_string());
            out.push(String::new());
            for (at, text) in earlier {
                let mark = recon(
                    plan,
                    |e| matches!(e, Event::Context { id, text: x } if *id == t.id && x == text),
                );
                out.push(format!("**{}**{mark}", when(*at, tz)));
                out.push(String::new());
                fenced(text, out);
            }
        }
    } else if detail {
        out.push("**Context**: none recorded.".to_string());
        out.push(String::new());
    }
}

/// The brief for the whole current plan, or for one task (and its subtasks).
/// `id` must exist (see `exists`); an unknown id yields the whole-project brief.
pub fn render(board: &Board, project: &str, id: Option<TaskId>, now: Ts) -> String {
    render_in(board, project, id, now, &jiff::tz::TimeZone::system())
}

fn render_in(
    board: &Board,
    project: &str,
    id: Option<TaskId>,
    now: Ts,
    tz: &jiff::tz::TimeZone,
) -> String {
    let project = board.name.as_deref().unwrap_or(project);
    let plan = board.current();
    let id = id.filter(|i| plan.task(*i).is_some());
    let in_scope = |t: TaskId| match id {
        None => true,
        Some(i) => t == i || t.parent() == Some(i),
    };

    let mut out: Vec<String> = Vec::new();
    match id {
        None => out.push(format!("# Handoff: {project}")),
        Some(i) => out.push(format!("# Handoff: {project}, task {i}")),
    }
    out.push(String::new());
    if let Some(a) = &board.about {
        out.push(format!("What this project is: {}", quote(a)));
        out.push(String::new());
    }
    let (done, total) = plan.counts();
    out.push(format!(
        "Plan {}, {done}/{total} done. Generated {}.",
        plan.number,
        when(now, tz)
    ));
    if board.detail {
        out.push("Detail mode is on: tasks carry descriptions and context notes.".to_string());
    } else {
        out.push(
            "Detail mode is off, so descriptions and context may be missing; \
             the tasks, states, questions and decisions below are complete."
                .to_string(),
        );
    }
    out.push(String::new());
    let active_agents = board.active_agents();
    if !active_agents.is_empty() || !board.locks.is_empty() {
        out.push("## Agents & Locks".to_string());
        out.push(String::new());
        for a in active_agents {
            let role = if board.master.as_deref() == Some(a.handle.as_str()) {
                "master"
            } else {
                "worker"
            };
            out.push(format!(
                "- @{} ({role}, {}, {}, {})",
                a.handle,
                a.tool,
                a.color,
                a.mode.word()
            ));
        }
        if let Some((at, note)) = &board.master_note {
            out.push(format!(
                "- Master handoff note ({}): {}",
                when(*at, tz),
                quote(note)
            ));
        }
        for l in board.locks.values() {
            let reason = l
                .reason
                .as_deref()
                .map(|r| format!(" — {}", quote(r)))
                .unwrap_or_default();
            out.push(format!(
                "- Lock `{}` held by @{}{reason}",
                l.resource, l.owner
            ));
        }
        out.push(String::new());
    }
    if let Some(p) = id.and_then(|i| i.parent()).and_then(|p| plan.task(p)) {
        out.push(format!(
            "This task is part of {} {}.",
            p.id,
            quote(&p.title)
        ));
        out.push(String::new());
        if let Some(d) = &p.description {
            let mark = recon(
                plan,
                |e| matches!(e, Event::Described { id, text } if *id == p.id && text == d),
            );
            out.push(format!("**Parent description**{mark}"));
            out.push(String::new());
            fenced(d, &mut out);
        }
    }

    out.push("## Tasks".to_string());
    out.push(String::new());
    let tasks: Vec<&Task> = plan
        .visible_tasks()
        .into_iter()
        .filter(|t| in_scope(t.id))
        .collect();
    if tasks.is_empty() {
        out.push("No tasks in the current plan.".to_string());
        out.push(String::new());
    }
    for t in &tasks {
        task_block(plan, t, board.detail, tz, &mut out);
    }

    // Project: open and answered questions (settled ones must not be re-asked); retired
    // ones no longer matter and are left out. One task: every state.
    let mut questions: Vec<_> = plan
        .questions
        .values()
        .filter(|q| match id {
            None => matches!(q.state, QState::Open | QState::Answered(_)),
            Some(_) => q.task.is_some_and(in_scope),
        })
        .collect();
    // Most urgent first, as everywhere else.
    questions.sort_by_key(|q| (q.priority.unwrap_or(4), q.q));
    out.push("## Questions".to_string());
    out.push(String::new());
    if questions.is_empty() {
        out.push("None.".to_string());
    }
    for q in questions {
        let st = match &q.state {
            QState::Open => "OPEN".to_string(),
            QState::Answered(a) => format!("ANSWERED {}", quote(a)),
            QState::Retired(a) => format!("RETIRED {}", quote(a)),
        };
        let prio = q.priority.map_or(String::new(), |p| format!(", P{p}"));
        let blocks = match q.task {
            Some(t) if q.state == QState::Open => format!(", blocks task {t}"),
            Some(t) => format!(", task {t}"),
            None => String::new(),
        };
        let mark = recon(plan, |e| matches!(e, Event::Ask { q: x, .. } if *x == q.q));
        let pick = q.pick.as_ref().map_or(String::new(), |(sure, p)| {
            format!("; pick {}, {sure}% sure", quote(p))
        });
        out.push(format!(
            "- {} {} ({st}{prio}{blocks}){mark}{pick}",
            q.q,
            quote(&q.text)
        ));
        if !q.options.is_empty() {
            let opts: Vec<String> = q
                .options
                .iter()
                .enumerate()
                .map(|(i, o)| format!("{} {}", i + 1, quote(o)))
                .collect();
            out.push(format!("  - options: {}", opts.join(", ")));
        }
        if let Some(w) = &q.why {
            out.push(format!("  - why: {}", quote(w)));
        }
    }
    out.push(String::new());

    let decisions: Vec<_> = plan
        .decisions
        .iter()
        .filter(|d| id.is_none() || d.task.is_some_and(in_scope))
        .collect();
    out.push("## Decisions".to_string());
    out.push(String::new());
    if decisions.is_empty() {
        out.push("None.".to_string());
    }
    for d in decisions {
        let mut links = String::new();
        if let Some(q) = d.q {
            links.push_str(&format!(", answers {q}"));
        }
        if let Some(t) = d.task {
            links.push_str(&format!(", task {t}"));
        }
        let mark = recon(
            plan,
            |e| matches!(e, Event::Decide { d: x, .. } if *x == d.d),
        );
        out.push(format!(
            "- {} {} ({}{links}){mark}",
            d.d,
            quote(&d.text),
            when(d.at, tz)
        ));
        if let Some(body) = &d.body {
            out.push(format!("  - context: {}", quote(body)));
        }
        for a in &d.alts {
            out.push(format!("  - not chosen: {}", quote(a)));
        }
    }
    out.push(String::new());

    if id.is_none() {
        let next: Vec<String> = plan
            .visible_tasks()
            .into_iter()
            .filter(|t| t.status == Status::Defined && plan.is_leaf(t))
            .take(3)
            .map(|t| format!("- {} {}", t.id, quote(&t.title)))
            .collect();
        out.push("## Next".to_string());
        out.push(String::new());
        if next.is_empty() {
            out.push("Nothing waiting to start.".to_string());
        }
        out.extend(next);
        out.push(String::new());
    }

    out.push("## How to continue".to_string());
    out.push(String::new());
    let extra = if board.detail {
        "Detail mode is on, so also use `estado describe ID \"brief\"` and \
         `estado context ID \"what changed, why, what is left, what to watch out for\"` \
         so the next reader can pick up where you stop."
    } else {
        "Detail mode is off, so `estado describe ID \"brief\"` and `estado context ID \"...\"` \
         are optional; use them only if the user wants a log another agent can pick up from."
    };
    out.push(format!(
        "This project records its progress with estado, an append-only log in `.estado/log`. \
         Run `estado status` to see the current state (add `--full` for everything). \
         As you work, log it: `estado start ID`, `estado progress ID PCT \"what happened\"`, \
         `estado done ID \"result\"`, `estado ask [ID] \"question\" --priority P2 --pick \"choice\" --sure 70` when you need the user, \
         `estado decide \"decision, and why\"`, and `estado committed ID` after each commit. \
         {extra} Never edit the log by hand."
    ));
    let mut s = out.join("\n");
    s.push('\n');
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::parse_all;
    use crate::replay::replay;

    const GLYPHS: &[&str] = &[
        "⬜", "🔄", "⏳", "✅", "❌", "🚫", "❓", "💾", "🌐", "🔀", "❗", "▶", "💬", "🐢", "📌",
    ];

    fn board(log: &str) -> Board {
        replay(&parse_all(&format!("# estado log v1\n{log}")))
    }

    fn render(b: &Board, p: &str, id: Option<TaskId>, now: Ts) -> String {
        render_in(b, p, id, now, &jiff::tz::TimeZone::UTC)
    }

    fn now() -> Ts {
        "2026-12-10T16:00:00Z".parse().unwrap()
    }

    const FIXTURE: &str = "\
2026-12-10T15:00:00+00:00 DETAIL_ON
2026-12-10T15:01:00+00:00 NEW_TASK 1 \"Parser\"
2026-12-10T15:01:01+00:00 NEW_TASK 2 \"Storage\"
2026-12-10T15:01:02+00:00 NEW_SUBTASK 2.1 \"Schema\"
2026-12-10T15:01:03+00:00 NEW_SUBTASK 2.2 \"Migrations\"
2026-12-10T15:02:00+00:00 TASK_DESCRIBED 1 \"Parse the input.\\nMust not allocate.\"
2026-12-10T15:03:00+00:00 TASK_STARTED 1
2026-12-10T15:04:00+00:00 TASK_CONTEXT 1 \"first pass done\\nsee parser.rs\"
2026-12-10T15:05:00+00:00 TASK_CONTEXT 1 \"second pass: handles quotes\"
2026-12-10T15:06:00+00:00 TASK_PROGRESS 1 40% \"quotes work\"
2026-12-10T15:07:00+00:00 TASK_COMMITTED 1 abc1234
2026-12-10T15:08:00+00:00 SUBTASK_DESCRIBED 2.1 \"Tables for tasks\"
2026-12-10T15:09:00+00:00 OPEN_QUESTION Q1 2 \"sqlite or files?\"
2026-12-10T15:10:00+00:00 OPEN_QUESTION Q2 \"unrelated?\"
2026-12-10T15:11:00+00:00 DECISION D1 1 \"hand written parser\"
";

    #[test]
    fn whole_project_has_every_section_and_full_text() {
        let s = render(&board(FIXTURE), "demo", None, now());
        for want in [
            "# Handoff: demo\n",
            "Generated 2026-12-10 16:00.",
            "Detail mode is on",
            "### 1 \"Parser\" - IN_PROGRESS 40%",
            "### 2 \"Storage\" - DEFINED 0%",
            "#### 2.1 \"Schema\" - DEFINED",
            "**Latest context** (2026-12-10 15:05)\n\n```\nsecond pass: handles quotes\n```",
            "**Earlier context** (oldest first)",
            "**2026-12-10 15:04**\n\n```\nfirst pass done\nsee parser.rs\n```",
            "```\nParse the input.\nMust not allocate.\n```",
            "- Commits: abc1234",
            "Tables for tasks",
            "- Q1 \"sqlite or files?\" (OPEN, blocks task 2)",
            "- Q2 \"unrelated?\" (OPEN)",
            "- D1 \"hand written parser\"",
            "## Next",
            "## How to continue",
            "estado status",
        ] {
            assert!(s.contains(want), "missing {want:?} in:\n{s}");
        }
        assert!(s.contains("**Description**: none recorded."));
        assert!(
            s.find("Latest context").unwrap() < s.find("Earlier context").unwrap(),
            "latest first"
        );
        assert!(s.find("### 1 ").unwrap() < s.find("### 2 ").unwrap());
    }

    #[test]
    fn names_only() {
        let s = render(&board(FIXTURE), "demo", None, now());
        for g in GLYPHS {
            assert!(!s.contains(g), "glyph {g} leaked");
        }
        assert!(!s.contains('▓') && !s.contains('░'));
    }

    #[test]
    fn task_variant_is_scoped() {
        let b = board(FIXTURE);
        let s = render(&b, "demo", Some("2".parse().unwrap()), now());
        assert!(s.contains("task 2\n"));
        assert!(s.contains("### 2 ") && s.contains("#### 2.1 ") && s.contains("#### 2.2 "));
        assert!(!s.contains("### 1 \"Parser\""));
        assert!(s.contains("Q1") && !s.contains("Q2"));
        assert!(!s.contains("hand written parser"));
        assert!(!s.contains("## Next"));

        let s = render(&b, "demo", Some("1".parse().unwrap()), now());
        assert!(s.contains("hand written parser") && !s.contains("Q1"));

        let s = render(&b, "demo", Some("2.1".parse().unwrap()), now());
        assert!(s.contains("part of 2 \"Storage\""));
        assert!(s.contains("#### 2.1 ") && !s.contains("2.2 \""));
    }

    #[test]
    fn exists_checks_live_tasks() {
        let b = board(&format!(
            "{FIXTURE}2026-12-10T15:12:00+00:00 DELETE_TASK 1\n"
        ));
        assert!(!exists(&b, "1".parse().unwrap()));
        assert!(exists(&b, "2.1".parse().unwrap()));
        assert!(!exists(&b, "9".parse().unwrap()));
    }

    #[test]
    fn detail_off_says_so_and_still_lists_work() {
        let s = render(
            &board("2026-12-10T15:01:00+00:00 NEW_TASK 1 \"A\"\n"),
            "demo",
            None,
            now(),
        );
        assert!(s.contains("Detail mode is off"));
        assert!(s.contains("### 1 \"A\" - DEFINED"));
        assert!(!s.contains("none recorded"));
        assert!(s.contains("None."));
        assert!(s.contains("are optional"));
    }

    #[test]
    fn reconstructed_lines_are_marked() {
        let log = "\
2026-12-10T15:00:00+00:00 BACKFILL_START \"from memory\"
2026-12-10T15:00:01+00:00 NEW_TASK 1 \"Old\"
2026-12-10T15:00:02+00:00 TASK_CONTEXT 1 \"old note\"
2026-12-10T15:00:03+00:00 TASK_CONTEXT 1 \"older note\"
2026-12-10T15:00:04+00:00 BACKFILL_END 3
2026-12-10T15:01:00+00:00 NEW_TASK 2 \"New\"
";
        let s = render(&board(log), "demo", None, now());
        assert!(s.contains("### 1 \"Old\" - DEFINED (reconstructed)"), "{s}");
        assert!(s.contains("### 2 \"New\" - DEFINED\n"), "{s}");
        assert!(
            s.contains("**2026-12-10 15:00** (reconstructed)\n\n```\nold note"),
            "{s}"
        );
        assert!(
            s.contains("**Latest context** (2026-12-10 15:00) (reconstructed)"),
            "{s}"
        );
    }

    #[test]
    fn free_text_cannot_break_the_brief() {
        let nasty = "intro\n## Tasks\n---\n```\ncode\n```\n````\n### 9 \"fake\" - DONE";
        let log = format!(
            "2026-12-10T15:01:00+00:00 NEW_TASK 1 \"A\"\n\
             2026-12-10T15:02:00+00:00 TASK_DESCRIBED 1 {}\n\
             2026-12-10T15:03:00+00:00 TASK_CONTEXT 1 {}\n\
             2026-12-10T15:04:00+00:00 TASK_CONTEXT 1 {}\n",
            quote(nasty),
            quote(nasty),
            quote(nasty)
        );
        let s = render(&board(&log), "demo", None, now());
        // The text survives intact, inside a fence longer than its longest backtick run.
        assert!(
            s.matches(&format!("`````\n{nasty}\n`````\n")).count() == 3,
            "{s}"
        );
        // Outside the fences the brief's own sections each appear once, in order.
        let mut outside = String::new();
        let mut open: Option<usize> = None;
        for l in s.lines() {
            let run = l.chars().take_while(|c| *c == '`').count();
            match open {
                None if run >= 3 => open = Some(run),
                Some(n) if run == n && l.len() == n => open = None,
                Some(_) => {}
                None => outside.push_str(&format!("{l}\n")),
            }
        }
        let heads: Vec<&str> = outside.lines().filter(|l| l.starts_with("## ")).collect();
        assert_eq!(
            heads,
            [
                "## Tasks",
                "## Questions",
                "## Decisions",
                "## Next",
                "## How to continue"
            ]
        );
        assert!(!outside.contains("---") && !outside.contains("fake"));
    }

    #[test]
    fn answered_questions_listed_retired_not() {
        let log = "\
2026-12-10T15:01:00+00:00 NEW_TASK 1 \"A\"
2026-12-10T15:02:00+00:00 OPEN_QUESTION Q1 \"zstd or lz4?\"
2026-12-10T15:03:00+00:00 QUESTION_ANSWERED Q1 \"zstd\"
2026-12-10T15:04:00+00:00 OPEN_QUESTION Q2 \"moot?\"
2026-12-10T15:05:00+00:00 QUESTION_RETIRED Q2 \"gone\"
";
        let s = render(&board(log), "demo", None, now());
        assert!(s.contains("Q1 \"zstd or lz4?\" (ANSWERED \"zstd\")"), "{s}");
        assert!(!s.contains("Q2"), "{s}");
    }

    #[test]
    fn subtask_brief_carries_parent_description() {
        let log = "\
2026-12-10T15:01:00+00:00 NEW_TASK 1 \"Parent\"
2026-12-10T15:01:01+00:00 NEW_SUBTASK 1.1 \"Child\"
2026-12-10T15:02:00+00:00 TASK_DESCRIBED 1 \"the big goal\"
";
        let s = render(&board(log), "demo", Some("1.1".parse().unwrap()), now());
        assert!(
            s.contains("**Parent description**\n\n```\nthe big goal\n```"),
            "{s}"
        );
    }

    #[test]
    fn reconstructed_marks_description_and_progress() {
        let log = "\
2026-12-10T15:00:00+00:00 BACKFILL_START \"x\"
2026-12-10T15:00:01+00:00 NEW_TASK 1 \"Old\"
2026-12-10T15:00:02+00:00 TASK_DESCRIBED 1 \"brief\"
2026-12-10T15:00:03+00:00 TASK_PROGRESS 1 50% \"half\"
2026-12-10T15:00:04+00:00 BACKFILL_END 3
";
        let s = render(&board(log), "demo", None, now());
        assert!(s.contains("**Description** (reconstructed)"), "{s}");
        assert!(s.contains("Last progress: \"half\" (reconstructed)"), "{s}");
    }

    #[test]
    fn cancelled_task_has_its_own_brief() {
        let log = "\
2026-12-10T15:01:00+00:00 NEW_TASK 1 \"A\"
2026-12-10T15:02:00+00:00 TASK_CANCELLED 1 \"not needed\"
";
        let b = board(log);
        assert!(exists(&b, "1".parse().unwrap()));
        let s = render(&b, "demo", Some("1".parse().unwrap()), now());
        assert!(s.contains("### 1 \"A\" - CANCELLED"), "{s}");
    }
}
