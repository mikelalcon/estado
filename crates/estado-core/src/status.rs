//! `estado status`: the compact restore summary (names only, no icons).

use std::path::{Path, PathBuf};

use crate::event::{Event, Stall};
use crate::format::{Token, render_entry};
use crate::replay::{Board, Plan, QState, Session, Status, Task};

const MAX_LINES: usize = 30;
const MAX_GROUP: usize = 8;
const DESCRIBE_MAX: usize = 60;

pub struct StatusOpts {
    pub full: bool,
    pub now: jiff::Timestamp,
    pub home: Option<PathBuf>,
    pub git_repo: bool,
}

fn quote(s: &str) -> String {
    serde_json::to_string(s).expect("string serializes")
}

/// Titles/messages are cut to this many characters unless `--full`.
const TEXT_MAX: usize = 120;

/// Quote free text, shortened to `TEXT_MAX` unless `full`. Not for questions.
fn qs(s: &str, full: bool) -> String {
    if full {
        quote(s)
    } else {
        quote(&clip(s.to_string(), TEXT_MAX))
    }
}

fn clip(s: String, max: usize) -> String {
    if s.chars().count() <= max {
        return s;
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// The log line without its timestamp, cut to 60 characters (no text for briefs and context).
pub fn describe(ev: &Event) -> String {
    // Briefs and context notes are long and are not for the summary: name and id only.
    if let Event::Described { id, .. } | Event::Context { id, .. } = ev {
        return format!("{} {id}", ev.name());
    }
    let args: Vec<Token> = ev.args();
    let line = render_entry("", ev.name(), &args);
    clip(line.trim_start().to_string(), DESCRIBE_MAX)
}

/// Newest session per tool, ordered most-recent first.
/// Falls back to active/recent `board.agents` sessions when `plan.sessions` is empty
/// (for example right after `estado clean`, since `board.agents` survives `CLEAN_TASKS`).
pub fn recent_sessions(board: &Board) -> Vec<Session> {
    let plan = board.current();
    let mut newest: Vec<Session> = Vec::new();
    for s in plan.sessions.iter().rev() {
        if !newest.iter().any(|n| n.agent == s.agent) {
            newest.push(s.clone());
        }
    }
    if !newest.is_empty() {
        newest.sort_by_key(|s| std::cmp::Reverse(s.at));
        return newest;
    }
    let mut agents: Vec<&crate::replay::AgentInfo> = board
        .agents
        .values()
        .filter(|a| !a.session_id.is_empty())
        .collect();
    agents.sort_by_key(|a| (std::cmp::Reverse(a.active), std::cmp::Reverse(a.last_seen)));
    for a in agents {
        if !newest.iter().any(|n| n.agent == a.tool) {
            newest.push(Session {
                agent: a.tool.clone(),
                id: a.session_id.clone(),
                folder: a.folder.clone(),
                at: a.last_seen,
            });
        }
    }
    newest
}

pub fn resume_command(s: &Session, home: Option<&Path>) -> String {
    let cd = s.folder.as_deref().map(|f| {
        if f.contains(char::is_whitespace) {
            // `~` does not expand inside quotes, so keep the absolute path.
            return format!("cd \"{f}\" && ");
        }
        let shown = match home.and_then(|h| h.to_str()).filter(|h| !h.is_empty()) {
            Some(h) if f == h => "~".to_string(),
            Some(h) if f.strip_prefix(h).is_some_and(|r| r.starts_with('/')) => {
                format!("~{}", &f[h.len()..])
            }
            _ => f.to_string(),
        };
        format!("cd {shown} && ")
    });
    let cd = cd.unwrap_or_default();
    match s.agent.as_str() {
        "claude" => format!("{cd}claude --resume {}", s.id),
        "codex" => format!("{cd}codex resume {}", s.id),
        "antigravity" => format!("{cd}agy --resume {}", s.id),
        other => format!("{cd}{other} session {}", s.id),
    }
}

fn stamp(at: jiff::Timestamp, now: jiff::Timestamp) -> String {
    let tz = jiff::tz::TimeZone::system();
    let z = at.to_zoned_datetime(tz.clone());
    if z.date() == now.to_zoned_datetime(tz).date() {
        z.strftime("%H:%M").to_string()
    } else {
        z.strftime("%m-%d %H:%M").to_string()
    }
}

fn timeline_items(plan: &Plan, n: usize, now: jiff::Timestamp) -> Vec<String> {
    plan.timeline
        .iter()
        .rev()
        .filter_map(|t| Some((t.at?, t.event.as_ref()?)))
        .filter(|(_, ev)| !matches!(ev, Event::Recalled { .. } | Event::Delivered { .. }))
        .take(n)
        .map(|(at, ev)| format!("{} {}", stamp(at, now), describe(ev)))
        .collect()
}

fn stalled_line(plan: &Plan, t: &Task, full: bool) -> String {
    let prio = t.priority.map_or(String::new(), |p| format!(" P{p}"));
    let owner = t
        .owner
        .as_deref()
        .map_or(String::new(), |o| format!(" @{o}"));
    let mut s = format!("STALLED {}{prio}{owner} {}", t.id, qs(&t.title, full));
    match &t.stall {
        Some(Stall::Question(q)) => {
            let state = plan.questions.get(q).map(|x| &x.state);
            match state {
                Some(QState::Answered(a)) => {
                    s.push_str(&format!(" ready to resume ({q} ANSWERED {})", qs(a, full)))
                }
                Some(QState::Retired(a)) => {
                    s.push_str(&format!(" ready to resume ({q} RETIRED {})", qs(a, full)))
                }
                _ => s.push_str(&format!(" waiting on {q}")),
            }
        }
        Some(Stall::Text(r)) => s.push_str(&format!(" {}", qs(r, full))),
        None => {}
    }
    s
}

fn in_progress_line(plan: &Plan, t: &Task, full: bool) -> String {
    let prio = t.priority.map_or(String::new(), |p| format!(" P{p}"));
    let owner = t
        .owner
        .as_deref()
        .map_or(String::new(), |o| format!(" @{o}"));
    let mut s = format!("IN_PROGRESS {}{prio}{owner} {}", t.id, qs(&t.title, full));
    if let Some(p) = plan.pct(t.id) {
        s.push_str(&format!(" {p}%"));
    }
    if let Some(m) = &t.msg {
        s.push_str(&format!(" {}", qs(m, full)));
    }
    if let Some(secs) = t.expect_secs {
        s.push_str(&format!(" ~{}", crate::event::format_duration(secs)));
    }
    if let Some(sl) = &t.slow {
        s.push_str(&format!(" slow: {}", qs(sl, full)));
    }
    s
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

/// Lines of one group; beyond `MAX_GROUP` they collapse into a "more" line when `cap`.
fn push_group(out: &mut Vec<String>, lines: Vec<String>, cap: bool) {
    if cap && lines.len() > MAX_GROUP + 1 {
        let more = lines.len() - MAX_GROUP;
        out.extend(lines.into_iter().take(MAX_GROUP));
        out.push(format!("… {more} more (estado status --full)"));
    } else {
        out.extend(lines);
    }
}

pub fn render(board: &Board, name: &str, opts: &StatusOpts) -> String {
    let name = board.name.as_deref().unwrap_or(name);
    let plan = board.current();
    let (done, total) = plan.counts();
    let mut head = vec![format!(
        "estado · {name} · plan {} · {done}/{total} done",
        plan.number
    )];
    if let Some(a) = &board.about {
        head.push(format!("ABOUT {}", quote(a)));
    }
    if board.detail {
        head.push("DETAIL ON".to_string());
    }
    let active_agents = board.active_agents();
    if !active_agents.is_empty() {
        let roster: Vec<String> = active_agents
            .iter()
            .map(|a| {
                let role = if board.master.as_deref() == Some(a.handle.as_str()) {
                    "*"
                } else {
                    ""
                };
                format!("@{}{role}({},{})", a.handle, a.color, a.mode.word())
            })
            .collect();
        head.push(format!("AGENTS {}", roster.join(" · ")));
    }
    if !board.locks.is_empty() {
        let locks: Vec<String> = board
            .locks
            .values()
            .map(|l| {
                format!(
                    "{}@{}{}",
                    l.resource,
                    l.owner,
                    l.reason
                        .as_deref()
                        .map_or(String::new(), |r| format!("({})", qs(r, opts.full)))
                )
            })
            .collect();
        head.push(format!("LOCKS {}", locks.join(" · ")));
    }

    let questions: Vec<String> = plan
        .open_questions()
        .into_iter()
        .map(|q| {
            let p = q.priority.map_or(String::new(), |p| format!(" P{p}"));
            let mut s = format!("OPEN_QUESTION {}{p} {}", q.q, quote(&q.text));
            if q.recall_pending {
                s.push_str(" RECALLED");
                if let Some((k, t)) = &q.reply {
                    s.push_str(&format!(" {} {}", k.word(), quote(t)));
                }
            }
            if let Some(t) = q.task {
                s.push_str(&format!(" task {t}"));
            }
            if let Some((sure, pick)) = &q.pick {
                s.push_str(&format!(" PICK {} {sure}%", quote(pick)));
            }
            s
        })
        .collect();
    head.extend(questions);
    head.extend(board.pending_messages().into_iter().map(|m| {
        let on = m.target.map_or(String::new(), |t| format!(" on {t}"));
        let to =
            m.to.as_deref()
                .map_or(String::new(), |h| format!(" -> @{h}"));
        let by =
            m.by.as_deref()
                .map_or(String::new(), |h| format!(" by @{h}"));
        let from = m
            .from
            .as_ref()
            .map_or(String::new(), |f| format!(" from {f}"));
        format!(
            "MESSAGE {}{to}{on} {}{by}{from} WAITING",
            m.m,
            quote(&m.text)
        )
    }));

    let tasks = plan.visible_tasks();
    let stalled: Vec<String> = tasks
        .iter()
        .filter(|t| t.status == Status::Stalled)
        .map(|t| stalled_line(plan, t, opts.full))
        .collect();
    let working: Vec<String> = tasks
        .iter()
        .filter(|t| t.status == Status::InProgress)
        .map(|t| in_progress_line(plan, t, opts.full))
        .collect();

    let mut tail = Vec::new();
    let mut next_tasks: Vec<&Task> = tasks
        .iter()
        .copied()
        .filter(|t| t.status == Status::Defined && plan.is_leaf(t))
        .collect();
    next_tasks.sort_by_key(|t| (t.priority.unwrap_or(4), t.id));
    let next: Vec<String> = next_tasks
        .into_iter()
        .take(3)
        .map(|t| {
            let prio = t.priority.map_or(String::new(), |p| format!(" P{p}"));
            format!("{}{prio} {}", t.id, qs(&t.title, opts.full))
        })
        .collect();
    if !next.is_empty() {
        tail.push(format!("NEXT {}", next.join(" · ")));
    }
    if opts.git_repo {
        let ids: Vec<String> = tasks
            .iter()
            .filter(|t| plan.needs_commit(t))
            .map(|t| t.id.to_string())
            .collect();
        if !ids.is_empty() {
            tail.push(format!("NOT_COMMITTED {}", ids.join(", ")));
        }
    }
    let last = timeline_items(plan, 5, opts.now);
    if !last.is_empty() {
        tail.push(format!("LAST {}", last.join(" · ")));
    }
    for s in recent_sessions(board).into_iter().take(2) {
        tail.push(format!(
            "RESUME {}",
            resume_command(&s, opts.home.as_deref())
        ));
    }

    let uncapped = head.len() + stalled.len() + working.len() + tail.len();
    let cap = !opts.full && uncapped > MAX_LINES;
    let mut out = head;
    push_group(&mut out, stalled, cap);
    push_group(&mut out, working, cap);
    out.extend(tail);

    if opts.full {
        out.extend(full_sections(plan, opts.now));
    }
    let mut s = out.join("\n");
    s.push('\n');
    s
}

fn full_sections(plan: &Plan, now: jiff::Timestamp) -> Vec<String> {
    let mut out = vec![String::new(), "TASKS".to_string()];
    let line = |t: &Task, indent: &str| {
        let mut s = format!(
            "{indent}{} {} {}",
            t.id,
            quote(&t.title),
            state_name(t.status)
        );
        if let Some(p) = plan.pct(t.id) {
            s.push_str(&format!(" {p}%"));
        }
        if !t.commits.is_empty() {
            s.push_str(&format!(" commit {}", t.commits.join(",")));
        }
        if t.description.is_some() {
            s.push_str(" described");
        }
        if !t.context.is_empty() {
            s.push_str(&format!(" {} context", t.context.len()));
        }
        s
    };
    for t in plan.visible_tasks().into_iter().filter(|t| !t.id.is_sub()) {
        out.push(line(t, "  "));
        for c in plan.children(t.id.task) {
            out.push(line(c, "    "));
        }
    }
    if !plan.questions.is_empty() {
        out.push("QUESTIONS".to_string());
        for q in plan.questions.values() {
            let st = match &q.state {
                QState::Open => "OPEN".to_string(),
                QState::Answered(a) => format!("ANSWERED {}", quote(a)),
                QState::Retired(a) => format!("RETIRED {}", quote(a)),
            };
            out.push(format!("  {} {} {st}", q.q, quote(&q.text)));
        }
    }
    if !plan.decisions.is_empty() {
        out.push("DECISIONS".to_string());
        for d in &plan.decisions {
            out.push(format!("  {} {}", d.d, quote(&d.text)));
        }
    }
    out.push("EVENTS".to_string());
    out.extend(
        timeline_items(plan, 20, now)
            .into_iter()
            .map(|l| format!("  {l}")),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts() -> jiff::Timestamp {
        "2026-12-10T15:00:00Z".parse().unwrap()
    }
    fn sess(agent: &str, folder: Option<&str>) -> Session {
        Session {
            agent: agent.into(),
            id: "abc".into(),
            folder: folder.map(String::from),
            at: ts(),
        }
    }

    #[test]
    fn describe_short_is_unchanged() {
        let ev = Event::Answer {
            q: "Q3".parse().unwrap(),
            summary: "zstd".into(),
        };
        assert_eq!(describe(&ev), "QUESTION_ANSWERED Q3 \"zstd\"");
    }

    #[test]
    fn describe_cuts_at_60_chars_on_char_boundary() {
        let ev = Event::Answer {
            q: "Q3".parse().unwrap(),
            summary: "éé🚀日本語".repeat(20),
        };
        let d = describe(&ev);
        assert_eq!(d.chars().count(), 60);
        assert!(d.ends_with('…'));
        assert!(d.starts_with("QUESTION_ANSWERED Q3 \"éé"));
    }

    #[test]
    fn resume_variants() {
        let home = Path::new("/Users/me");
        let h = Some(home);
        assert_eq!(
            resume_command(&sess("claude", Some("/Users/me/dev/x")), h),
            "cd ~/dev/x && claude --resume abc"
        );
        assert_eq!(
            resume_command(&sess("claude", Some("/Users/me")), h),
            "cd ~ && claude --resume abc"
        );
        assert_eq!(
            resume_command(&sess("claude", Some("/Users/mex/dev")), h),
            "cd /Users/mex/dev && claude --resume abc"
        );
        assert_eq!(
            resume_command(&sess("codex", Some("/srv/p")), h),
            "cd /srv/p && codex resume abc"
        );
        assert_eq!(
            resume_command(&sess("antigravity", Some("/Users/me/dev/x")), h),
            "cd ~/dev/x && agy --resume abc"
        );
        assert_eq!(
            resume_command(&sess("antigravity", None), h),
            "agy --resume abc"
        );
        assert_eq!(
            resume_command(&sess("aider", Some("/srv/p")), h),
            "cd /srv/p && aider session abc"
        );
        assert_eq!(resume_command(&sess("aider", None), h), "aider session abc");
        assert_eq!(
            resume_command(&sess("claude", None), None),
            "claude --resume abc"
        );
        assert_eq!(
            resume_command(&sess("claude", Some("/Users/me/my dir")), h),
            "cd \"/Users/me/my dir\" && claude --resume abc"
        );
    }

    #[test]
    fn resume_survives_clean_via_agent_roster_fallback() {
        let log = "\
2026-12-10T10:00:00Z AGENT_JOIN agy-fox antigravity sky push sess-agy \"/Users/me/dev/x\"
2026-12-10T10:00:00Z SESSION antigravity sess-agy \"/Users/me/dev/x\"
2026-12-10T10:01:00Z AGENT_JOIN codex-otter codex amber pull sess-codex \"/Users/me/dev/x\"
2026-12-10T10:01:00Z SESSION codex sess-codex \"/Users/me/dev/x\"
2026-12-10T10:02:00Z CLEAN_TASKS \"fresh\"
";
        let board = crate::replay::replay(&crate::format::parse_all(log));
        assert!(board.current().sessions.is_empty());
        let rendered = render(
            &board,
            "x",
            &StatusOpts {
                full: false,
                now: ts(),
                home: Some(PathBuf::from("/Users/me")),
                git_repo: false,
            },
        );
        assert!(
            rendered.contains("RESUME cd ~/dev/x && agy --resume sess-agy"),
            "{rendered}"
        );
        assert!(
            rendered.contains("RESUME cd ~/dev/x && codex resume sess-codex"),
            "{rendered}"
        );
    }
}
