//! `estado import`: validate a reconstructed history and append it, wrapped in
//! `BACKFILL_START` / `BACKFILL_END`.

use crate::clock::stamp;
use crate::event::{EVENT_NAMES, Event};
use crate::format::{Entry, LogLine, parse_line, render_entry};
use crate::replay::Board;
use crate::store::{CmdError, Store};
use crate::write::{Outcome, check};
use jiff::{SignedDuration, Timestamp, ZonedDateTime};

pub const DEFAULT_NOTE: &str = "reconstructed from an earlier session";

/// Lines whose first word is not a timestamp inherit the previous timestamp.
fn with_timestamp(line: &str, inherited: &str) -> String {
    let first = line.split_whitespace().next().unwrap_or("");
    if first.parse::<Timestamp>().is_ok() {
        line.to_string()
    } else {
        format!("{inherited} {line}")
    }
}

/// One file line that parses and passes every rule except the board checks.
fn parse_event(line: &str, inherited: &str) -> Result<(Entry, Event), String> {
    let entry = match parse_line(&with_timestamp(line, inherited)) {
        LogLine::Entry(e) => e,
        _ => return Err("malformed line (expected: [TIMESTAMP] EVENT args...)".into()),
    };
    let Some(ev) = Event::from_entry(&entry) else {
        return Err(if EVENT_NAMES.contains(&entry.event.as_str()) {
            format!("wrong arguments for {}", entry.event)
        } else {
            format!("unknown event {}", entry.event)
        });
    };
    if matches!(
        ev,
        Event::Session { .. }
            | Event::BackfillStart { .. }
            | Event::BackfillEnd { .. }
            | Event::AgentJoin { .. }
            | Event::AgentLeave { .. }
            | Event::AgentMaster { .. }
            | Event::TaskClaim { .. }
            | Event::TaskRelease { .. }
            | Event::TaskOffer { .. }
            | Event::ResourceLock { .. }
            | Event::ResourceUnlock { .. }
            | Event::MessageDelivered { .. }
    ) {
        return Err(format!(
            "{} is reserved and cannot be imported",
            entry.event
        ));
    }
    if ev.name() != entry.event {
        return Err(format!(
            "{} does not match its id (use {})",
            entry.event,
            ev.name()
        ));
    }
    Ok((entry, ev))
}

/// Imported ids must be new: at or above what the board would hand out next.
fn check_fresh(board: &Board, ev: &Event) -> Result<(), String> {
    let used = |what: String| Err(format!("id already used: {what}"));
    match ev {
        Event::NewTask { id, .. } => {
            let next = board.alloc_task(id.sub.map(|_| id.task));
            if (id.task, id.sub) < (next.task, next.sub) {
                return used(id.to_string());
            }
        }
        Event::Ask { q, .. } if q.0 < board.alloc_q().0 => return used(q.to_string()),
        Event::Decide { d, .. } if d.0 < board.alloc_d().0 => return used(d.to_string()),
        Event::Message { m, .. } if m.0 < board.alloc_m().0 => return used(m.to_string()),
        _ => {}
    }
    Ok(())
}

pub fn import(
    store: &Store,
    text: &str,
    note: &str,
    now: &ZonedDateTime,
) -> Result<Outcome, CmdError> {
    store.transact_many(|existing| {
        let mut board = existing.clone();
        let now_ts = now.timestamp();
        let limit = now_ts + SignedDuration::from_secs(60);
        let mut errors: Vec<String> = Vec::new();
        let mut warnings: Vec<String> = Vec::new();
        let mut rendered: Vec<String> = Vec::new();
        let mut inherited = stamp(now);
        let mut prev: Option<Timestamp> = None;
        let (mut tasks, mut questions, mut decisions) = (0, 0, 0);
        let mut predates = false;

        for (i, raw) in text.lines().enumerate() {
            let n = i + 1;
            let t = raw.trim();
            if t.is_empty() || t.starts_with('#') {
                continue;
            }
            let (entry, ev) = match parse_event(raw, &inherited) {
                Ok(x) => x,
                Err(m) => {
                    errors.push(format!("line {n}: {m}"));
                    continue;
                }
            };
            if entry.at > limit {
                errors.push(format!("line {n}: timestamp {} is in the future", entry.ts));
                continue;
            }
            if prev.is_some_and(|p| entry.at < p) {
                errors.push(format!(
                    "line {n}: timestamp {} is earlier than the previous line",
                    entry.ts
                ));
                continue;
            }
            if let Err(m) = check_fresh(&board, &ev) {
                errors.push(format!("line {n}: {m}"));
                continue;
            }
            match check(&board, &ev) {
                Ok(w) => warnings.extend(w.map(|w| format!("line {n}: {w}"))),
                Err(e) => {
                    errors.push(format!("line {n}: {e}"));
                    continue;
                }
            }
            if prev.is_none() && existing.last_at.is_some_and(|l| entry.at < l) {
                predates = true;
            }
            match ev {
                Event::NewTask { .. } => tasks += 1,
                Event::Ask { .. } => questions += 1,
                Event::Decide { .. } => decisions += 1,
                _ => {}
            }
            prev = Some(entry.at);
            inherited = entry.ts.clone();
            rendered.push(render_entry(&entry.ts, ev.name(), &ev.args()));
            board.push(&LogLine::Entry(entry));
        }
        if errors.is_empty() && rendered.is_empty() {
            errors.push("no events to import".into());
        }
        if !errors.is_empty() {
            return Err(CmdError::Usage(errors.join("\n")));
        }
        if predates {
            warnings.insert(
                0,
                "imported history predates the last log entry; appended after it".into(),
            );
        }
        let n = rendered.len();
        let at = stamp(now);
        let start = Event::BackfillStart { note: note.into() };
        let end = Event::BackfillEnd { count: n as u32 };
        let mut lines = vec![render_entry(&at, start.name(), &start.args())];
        lines.extend(rendered);
        lines.push(render_entry(&at, end.name(), &end.args()));
        Ok((
            lines,
            Outcome {
                stdout: format!(
                    "imported {n} events (tasks: {tasks}, questions: {questions}, decisions: {decisions})"
                ),
                warning: (!warnings.is_empty()).then(|| warnings.join("\nwarning: ")),
            },
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts() -> ZonedDateTime {
        "2026-12-10T15:00:00+00:00[UTC]".parse().unwrap()
    }

    #[test]
    fn import_rejects_duplicate_mid_and_live_only_events() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::new(crate::project::init(d.path()).unwrap());

        // First M1 succeeds.
        import(
            &store,
            "2026-12-10T10:00:00Z MESSAGE M1 \"first\"\n",
            DEFAULT_NOTE,
            &ts(),
        )
        .unwrap();

        // Reusing M1 fails.
        let err = import(
            &store,
            "2026-12-10T10:01:00Z MESSAGE M1 \"dup\"\n",
            DEFAULT_NOTE,
            &ts(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("id already used: M1"), "{err}");

        // Duplicate M2 within the same import file also fails.
        let err = import(
            &store,
            "2026-12-10T10:01:00Z MESSAGE M2 \"a\"\n2026-12-10T10:02:00Z MESSAGE M2 \"b\"\n",
            DEFAULT_NOTE,
            &ts(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("id already used: M2"), "{err}");

        // Live-only agent & delivery events are rejected as reserved.
        for line in [
            "2026-12-10T10:00:00Z AGENT_JOIN agy-fox antigravity sky push s1 \"/p\"",
            "2026-12-10T10:00:00Z AGENT_LEAVE agy-fox \"done\"",
            "2026-12-10T10:00:00Z AGENT_MASTER agy-fox",
            "2026-12-10T10:00:00Z TASK_CLAIM 1 agy-fox",
            "2026-12-10T10:00:00Z TASK_RELEASE 1 agy-fox",
            "2026-12-10T10:00:00Z TASK_OFFER 1 agy-fox codex-owl",
            "2026-12-10T10:00:00Z RESOURCE_LOCK build agy-fox",
            "2026-12-10T10:00:00Z RESOURCE_UNLOCK build agy-fox",
            "2026-12-10T10:00:00Z MESSAGE_DELIVERED M1",
        ] {
            let err = import(&store, line, DEFAULT_NOTE, &ts()).unwrap_err();
            assert!(
                err.to_string().contains("reserved and cannot be imported"),
                "{line}: {err}"
            );
        }
    }
}
