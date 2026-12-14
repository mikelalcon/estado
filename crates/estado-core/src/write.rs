//! Core event validation and client-safe write verbs (messages and question replies).

use crate::event::{Event, ReplyKind, Stall};
use crate::ids::{EntityId, QId, TaskId};
use crate::replay::{Board, Plan, QState, Status};
use crate::store::{CmdError, Store};

#[derive(Debug)]
pub struct Outcome {
    pub stdout: String,
    pub warning: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecallAction {
    Accept,
    Reject,
    Option,
}

fn usage<T>(m: impl Into<String>) -> Result<T, CmdError> {
    Err(CmdError::Usage(m.into()))
}

fn ok(stdout: String, warning: Option<String>) -> Outcome {
    Outcome { stdout, warning }
}

fn status_name(s: Status) -> &'static str {
    match s {
        Status::Defined => "DEFINED",
        Status::InProgress => "IN_PROGRESS",
        Status::Stalled => "STALLED",
        Status::Done => "DONE",
        Status::Failed => "FAILED",
        Status::Cancelled => "CANCELLED",
    }
}

fn state_name(s: &QState) -> &'static str {
    match s {
        QState::Open => "OPEN",
        QState::Answered(_) => "ANSWERED",
        QState::Retired(_) => "RETIRED",
    }
}

/// The task's current status; error if unknown or deleted.
fn live(plan: &Plan, id: TaskId) -> Result<Status, CmdError> {
    match plan.task(id) {
        Some(t) => Ok(t.status),
        None => usage(format!("unknown task id {id} in the current plan")),
    }
}

/// Warning when `verb` is odd from the task's current status.
fn odd(
    plan: &Plan,
    id: TaskId,
    verb: &str,
    allowed: &[Status],
) -> Result<Option<String>, CmdError> {
    let st = live(plan, id)?;
    Ok((!allowed.contains(&st))
        .then(|| format!("{id} is {}; {verb} is unusual here", status_name(st))))
}

fn open_question(plan: &Plan, q: QId) -> Result<(), CmdError> {
    match plan.questions.get(&q) {
        None => usage(format!("unknown question {q} in the current plan")),
        Some(x) if x.state != QState::Open => {
            usage(format!("{q} is not open (it is {})", state_name(&x.state)))
        }
        Some(_) => Ok(()),
    }
}

fn known_question(plan: &Plan, q: QId) -> Result<(), CmdError> {
    if plan.questions.contains_key(&q) {
        Ok(())
    } else {
        usage(format!("unknown question {q} in the current plan"))
    }
}

/// Longest description or context text, in bytes.
pub const MAX_TEXT: usize = 16 * 1024;

/// Longest project description, in characters: it has to fit one screen row.
pub const MAX_ABOUT: usize = 100;

/// Longest project display name, in characters.
pub const MAX_NAME: usize = 40;

/// Longest pick or option, in characters.
pub const MAX_CHOICE: usize = 200;

/// Most options one question offers: the viewer picks them with keys 1-9.
pub const MAX_OPTIONS: usize = 9;

fn choice_text(what: &str, text: &str) -> Result<(), CmdError> {
    let n = text.chars().count();
    if text.trim().is_empty() {
        return usage(format!("the {what} is empty"));
    }
    if n > MAX_CHOICE {
        return usage(format!(
            "the {what} is too long: {n} characters, max {MAX_CHOICE}"
        ));
    }
    Ok(())
}

/// The one validator for an event against the board: the same rules for the
/// write verbs and for `estado import`. `Ok(Some(w))` is a warning for an odd
/// transition; `Err` is a rejection.
pub fn check(board: &Board, ev: &Event) -> Result<Option<String>, CmdError> {
    let plan = board.current();
    const ACTIVE: &[Status] = &[Status::Defined, Status::InProgress, Status::Stalled];
    Ok(match ev {
        Event::NewTask { id, .. } => {
            if let Some(p) = id.parent() {
                live(plan, p)?;
            }
            None
        }
        Event::Start { id } => odd(plan, *id, "start", &[Status::Defined, Status::Failed])?,
        Event::Progress { id, .. } => odd(
            plan,
            *id,
            "progress",
            &[Status::Defined, Status::InProgress],
        )?,
        Event::Stall { id, on } => {
            let w = odd(plan, *id, "stall", &[Status::Defined, Status::InProgress])?;
            if let Stall::Question(q) = on {
                open_question(plan, *q)?;
            }
            w
        }
        Event::Resume { id, .. } => odd(plan, *id, "resume", &[Status::Stalled])?,
        Event::Done { id, .. } => odd(plan, *id, "done", ACTIVE)?,
        Event::Fail { id, .. } => odd(plan, *id, "fail", ACTIVE)?,
        Event::Cancel { id, .. } => odd(
            plan,
            *id,
            "cancel",
            &[
                Status::Defined,
                Status::InProgress,
                Status::Stalled,
                Status::Failed,
            ],
        )?,
        Event::Rename { id, .. }
        | Event::Delete { id, .. }
        | Event::Committed { id, .. }
        | Event::NoCommit { id, .. }
        | Event::Pushed { id, .. }
        | Event::Pr { id, .. } => {
            live(plan, *id)?;
            None
        }
        Event::Described { id, text } | Event::Context { id, text } => {
            live(plan, *id)?;
            if text.len() > MAX_TEXT {
                return usage(format!(
                    "text is {} bytes; the limit is {MAX_TEXT} (16 KiB)",
                    text.len()
                ));
            }
            None
        }
        Event::Expect { id, secs } => {
            live(plan, *id)?;
            if !(1..=604_800).contains(secs) {
                return usage("expected duration must be between 1s and 7d");
            }
            None
        }
        Event::TaskPriority { id, p } => {
            live(plan, *id)?;
            if *p > 3 {
                return usage(format!("priority must be P0 to P3, got P{p}"));
            }
            None
        }
        Event::Ask { task, .. } => {
            if let Some(t) = task {
                live(plan, *t)?;
            }
            None
        }
        Event::Answer { q, .. } | Event::Retire { q, .. } => {
            open_question(plan, *q)?;
            None
        }
        Event::Recalled { q, reply } => {
            open_question(plan, *q)?;
            if let Some((kind, t)) = reply {
                match kind {
                    ReplyKind::Text => {
                        if t.trim().is_empty() || t.len() > MAX_TEXT {
                            return usage("the reply must be 1 byte to 16 KiB of text");
                        }
                    }
                    ReplyKind::Accept | ReplyKind::Choose | ReplyKind::Reject => {
                        // A chosen option carries its number: "9. " on top of the option itself.
                        if t.trim().is_empty() || t.chars().count() > MAX_CHOICE + 3 {
                            return usage(format!(
                                "the reply must be 1 to {} characters",
                                MAX_CHOICE + 3
                            ));
                        }
                    }
                }
            }
            None
        }
        Event::Delivered { q } => {
            open_question(plan, *q)?;
            if !plan.questions[q].recall_pending {
                return usage(format!("{q} has no recall pending"));
            }
            None
        }
        Event::Decide { q, task, .. } => {
            if let Some(q) = q {
                known_question(plan, *q)?;
            }
            if let Some(t) = task {
                live(plan, *t)?;
            }
            None
        }
        Event::Message {
            target,
            to,
            by,
            text,
            from,
            ..
        } => {
            if let Some(t) = target {
                match t {
                    EntityId::Task(id) => {
                        live(plan, *id)?;
                    }
                    EntityId::Question(q) => known_question(plan, *q)?,
                    EntityId::Decision(d) => {
                        if !plan.decisions.iter().any(|x| x.d == *d) {
                            return usage(format!("unknown decision {d} in the current plan"));
                        }
                    }
                }
            }
            if let Some(h) = to
                && !crate::agents::is_valid_handle(h)
            {
                return usage(format!("invalid recipient agent handle {h:?}"));
            }
            if let Some(h) = by
                && !crate::agents::is_valid_handle(h)
            {
                return usage(format!("invalid sender agent handle {h:?}"));
            }
            if text.trim().is_empty() {
                return usage("the message is empty");
            }
            if text.len() > MAX_TEXT {
                return usage(format!(
                    "text is {} bytes; the limit is {MAX_TEXT} (16 KiB)",
                    text.len()
                ));
            }
            if let Some(f) = from {
                word("from", f)?;
            }
            None
        }
        Event::MessageReply { m, by, text } => {
            if !board.messages.contains_key(m) {
                return usage(format!("unknown message {m}"));
            }
            if let Some(h) = by
                && !crate::agents::is_valid_handle(h)
            {
                return usage(format!("invalid replying agent handle {h:?}"));
            }
            if text.trim().is_empty() || text.len() > MAX_TEXT {
                return usage("the reply must be 1 byte to 16 KiB of text");
            }
            None
        }
        Event::MessageDelivered { m, by } => {
            if let Some(h) = by
                && !crate::agents::is_valid_handle(h)
            {
                return usage(format!("invalid agent handle {h:?}"));
            }
            match board.messages.get(m) {
                None => return usage(format!("unknown message {m}")),
                Some(x) if x.delivered => return usage(format!("{m} was delivered already")),
                Some(_) => {}
            }
            None
        }
        Event::AgentJoin {
            handle,
            tool,
            color,
            session_id,
            ..
        } => {
            if !crate::agents::is_valid_handle(handle) {
                return usage(format!("invalid agent handle {handle:?}"));
            }
            word("tool", tool)?;
            if !crate::agents::is_valid_color(color) {
                return usage(format!("unknown agent color {color:?}"));
            }
            word("session id", session_id)?;
            None
        }
        Event::AgentLeave { handle, reason } => {
            if !crate::agents::is_valid_handle(handle) {
                return usage(format!("invalid agent handle {handle:?}"));
            }
            if let Some(r) = reason
                && r.len() > MAX_TEXT
            {
                return usage(format!(
                    "text is {} bytes; the limit is {MAX_TEXT} (16 KiB)",
                    r.len()
                ));
            }
            None
        }
        Event::AgentMaster { handle, note } => {
            if !crate::agents::is_valid_handle(handle) {
                return usage(format!("invalid agent handle {handle:?}"));
            }
            if !board.agents.contains_key(handle) {
                return usage(format!("unknown agent {handle:?}"));
            }
            if let Some(n) = note
                && n.len() > MAX_TEXT
            {
                return usage(format!(
                    "text is {} bytes; the limit is {MAX_TEXT} (16 KiB)",
                    n.len()
                ));
            }
            None
        }
        Event::TaskClaim { id, handle } | Event::TaskRelease { id, handle } => {
            live(plan, *id)?;
            if !crate::agents::is_valid_handle(handle) {
                return usage(format!("invalid agent handle {handle:?}"));
            }
            None
        }
        Event::TaskOffer { id, from, to, note } => {
            live(plan, *id)?;
            if !crate::agents::is_valid_handle(from) || !crate::agents::is_valid_handle(to) {
                return usage("invalid agent handle in task offer");
            }
            if from == to {
                return usage("cannot offer a task to yourself");
            }
            if let Some(n) = note
                && n.len() > MAX_TEXT
            {
                return usage(format!(
                    "text is {} bytes; the limit is {MAX_TEXT} (16 KiB)",
                    n.len()
                ));
            }
            None
        }
        Event::ResourceLock {
            resource,
            handle,
            reason,
        } => {
            word("resource", resource)?;
            if !crate::agents::is_valid_handle(handle) {
                return usage(format!("invalid agent handle {handle:?}"));
            }
            if let Some(r) = reason
                && r.len() > MAX_TEXT
            {
                return usage(format!(
                    "text is {} bytes; the limit is {MAX_TEXT} (16 KiB)",
                    r.len()
                ));
            }
            None
        }
        Event::ResourceUnlock { resource, handle } => {
            word("resource", resource)?;
            if !crate::agents::is_valid_handle(handle) {
                return usage(format!("invalid agent handle {handle:?}"));
            }
            None
        }
        Event::DecisionAlt { d, text } => {
            if !plan.decisions.iter().any(|x| x.d == *d) {
                return usage(format!("unknown decision {d} in the current plan"));
            }
            choice_text("alternative", text)?;
            None
        }
        Event::DecisionBody { d, text } => {
            if !plan.decisions.iter().any(|x| x.d == *d) {
                return usage(format!("unknown decision {d} in the current plan"));
            }
            if text.trim().is_empty() {
                return usage("the decision body is empty");
            }
            if text.len() > MAX_TEXT {
                return usage(format!(
                    "text is {} bytes; the limit is {MAX_TEXT} (16 KiB)",
                    text.len()
                ));
            }
            None
        }
        Event::Pick { q, text, .. } => {
            open_question(plan, *q)?;
            choice_text("pick", text)?;
            None
        }
        Event::QOption { q, text } => {
            open_question(plan, *q)?;
            choice_text("option", text)?;
            if plan.questions[q].options.len() >= MAX_OPTIONS {
                return usage(format!(
                    "{q} has {MAX_OPTIONS} options already; at most 9 options"
                ));
            }
            None
        }
        Event::Priority { q, .. } => {
            open_question(plan, *q)?;
            None
        }
        Event::Why { q, text } => {
            open_question(plan, *q)?;
            if text.len() > MAX_TEXT {
                return usage(format!(
                    "text is {} bytes; the limit is {MAX_TEXT} (16 KiB)",
                    text.len()
                ));
            }
            None
        }
        Event::About { text } => {
            let n = text.chars().count();
            if text.trim().is_empty() {
                return usage("the description is empty");
            }
            if text.contains(char::is_control) {
                return usage("the description must be one line: no line breaks or tabs");
            }
            if n > MAX_ABOUT {
                return usage(format!(
                    "the description is too long: {n} characters, max {MAX_ABOUT}"
                ));
            }
            None
        }
        Event::ProjectName { text } => {
            let n = text.chars().count();
            if text.trim().is_empty() {
                return usage("the project name is empty");
            }
            if text.contains(char::is_control) {
                return usage("the project name must be one line: no line breaks or tabs");
            }
            if n > MAX_NAME {
                return usage(format!(
                    "the project name is too long: {n} characters, max {MAX_NAME}"
                ));
            }
            None
        }
        Event::Clean { .. }
        | Event::DetailOn { .. }
        | Event::DetailOff { .. }
        | Event::Session { .. }
        | Event::BackfillStart { .. }
        | Event::BackfillEnd { .. } => None,
    })
}

pub fn word(what: &str, s: &str) -> Result<String, CmdError> {
    if s.is_empty() || s.chars().any(|c| c.is_whitespace() || c == '"') {
        return usage(format!("{what} must be one word, got {s:?}"));
    }
    Ok(s.to_string())
}

/// Write a user message (`MESSAGE Mn [TARGET] ...`), used by both the CLI/TUI and `estado-server`.
pub fn write_message(store: &Store, text: &str, from: Option<&str>) -> Result<Outcome, CmdError> {
    write_message_on(store, text, from, None)
}

/// Write a user message optionally anchored to an entity thread (`task`, `question`, or `decision`).
pub fn write_message_on(
    store: &Store,
    text: &str,
    from: Option<&str>,
    target: Option<EntityId>,
) -> Result<Outcome, CmdError> {
    write_message_full(store, text, from, target, None, None)
}

/// Write a human or agent-to-agent message with optional entity anchor and `@recipient` / `@sender`.
pub fn write_message_full(
    store: &Store,
    text: &str,
    from: Option<&str>,
    target: Option<EntityId>,
    to: Option<&str>,
    by: Option<&str>,
) -> Result<Outcome, CmdError> {
    store.transact_many_stamped(|b, stamp| {
        let resolved_to = match to {
            Some(q) => {
                if b.agents.is_empty() {
                    let h = crate::agents::strip_at(q.trim()).to_ascii_lowercase();
                    if !crate::agents::is_valid_handle(&h) {
                        return usage(format!("invalid agent handle {q:?}"));
                    }
                    Some(h)
                } else {
                    let info = b.resolve_agent(q).map_err(CmdError::Usage)?;
                    Some(info.handle.clone())
                }
            }
            None => None,
        };
        let resolved_by = match by {
            Some(q) => {
                if b.agents.is_empty() {
                    let h = crate::agents::strip_at(q.trim()).to_ascii_lowercase();
                    if !crate::agents::is_valid_handle(&h) {
                        return usage(format!("invalid sender agent handle {q:?}"));
                    }
                    Some(h)
                } else {
                    let info = b.resolve_agent(q).map_err(CmdError::Usage)?;
                    Some(info.handle.clone())
                }
            }
            None => None,
        };
        let m = b.alloc_m();
        let ev = Event::Message {
            m,
            target,
            to: resolved_to.clone(),
            by: resolved_by,
            text: text.to_string(),
            from: from.map(String::from),
        };
        let (lines, w) = checked_append_lines(b, stamp, vec![ev])?;
        let mut msg_out = format!("{m} SENT");
        if let Some(dst) = resolved_to.as_deref() {
            msg_out.push_str(&format!(" -> @{dst}"));
            if let Some(info) = b.agents.get(dst) {
                if !info.active {
                    msg_out.push_str(" (agent left; queued until rejoined)");
                } else if info.mode == crate::agents::DeliveryMode::Pull {
                    msg_out.push_str(
                        " (pull agent, no live waiter; delivers on next tool/stop/prompt or nudge)",
                    );
                }
            }
        }
        Ok((lines, ok(msg_out, w)))
    })
}

/// Set a task or subtask's priority (`TASK_PRIORITY ID Pn`), idempotent when unchanged.
/// Used by both CLI and `estado-server`.
pub fn write_task_priority(store: &Store, id: TaskId, p: u8) -> Result<Outcome, CmdError> {
    let now = crate::clock::now();
    store.transact_opt_at(&now, |b| {
        let ev = Event::TaskPriority { id, p };
        check(b, &ev)?;
        let same = b.current().task(id).is_some_and(|t| t.priority == Some(p));
        Ok((!same).then_some(ev))
    })?;
    Ok(ok(format!("{id} PRIORITY P{p}"), None))
}

/// Set the project's display name (`PROJECT_NAME "..."`), idempotent when unchanged.
/// Used by both CLI/TUI and `estado-server`.
pub fn write_name(store: &Store, text: &str) -> Result<Outcome, CmdError> {
    let now = crate::clock::now();
    let text = text.trim();
    store.transact_opt_at(&now, |b| {
        let ev = Event::ProjectName {
            text: text.to_string(),
        };
        check(b, &ev)?;
        Ok((b.name.as_deref() != Some(text)).then_some(ev))
    })?;
    Ok(ok("NAME SET".to_string(), None))
}

/// Write a question recall/reply (`QUESTION_RECALLED Qn ...`), idempotent when the same
/// request already waits for delivery. Used by both CLI/TUI and `estado-server`.
pub fn write_recall(
    store: &Store,
    q: QId,
    how: Option<RecallAction>,
    n: Option<u8>,
) -> Result<Outcome, CmdError> {
    let now = crate::clock::now();
    store.transact_opt_at(&now, |b| {
        check(b, &Event::Recalled { q, reply: None })?;
        let question = &b.current().questions[&q];
        let pick = || {
            question
                .pick
                .as_ref()
                .map(|(_, p)| p.clone())
                .ok_or_else(|| CmdError::Usage(format!("{q} has no pick to accept or reject")))
        };
        if n.is_some() && how != Some(RecallAction::Option) {
            return usage("a number goes only with option: estado recall Qn option N");
        }
        let reply = match how {
            None => None,
            Some(RecallAction::Accept) => Some((ReplyKind::Accept, pick()?)),
            Some(RecallAction::Reject) => Some((ReplyKind::Reject, pick()?)),
            Some(RecallAction::Option) => {
                let i = n.unwrap_or(0) as usize;
                let o = i
                    .checked_sub(1)
                    .and_then(|i| question.options.get(i))
                    .ok_or_else(|| {
                        CmdError::Usage(match question.options.len() {
                            0 => format!("{q} has no options"),
                            k => format!("{q} has {k} options; choose one from 1 to {k}"),
                        })
                    })?;
                Some((ReplyKind::Choose, format!("{i}. {o}")))
            }
        };
        let ev = Event::Recalled { q, reply };
        check(b, &ev)?;
        // The same request already waits for delivery: nothing to write.
        let Event::Recalled { reply, .. } = &ev else {
            unreachable!()
        };
        Ok((!(question.recall_pending && question.reply == *reply)).then_some(ev))
    })?;
    Ok(ok(format!("{q} RECALLED"), None))
}

/// Write a free-text question reply (`QUESTION_RECALLED Qn text "..."`), idempotent when
/// the same text already waits for delivery.
pub fn write_recall_text(store: &Store, q: QId, text: &str) -> Result<Outcome, CmdError> {
    let trimmed = text.trim();
    let now = crate::clock::now();
    store.transact_opt_at(&now, |b| {
        let reply = Some((ReplyKind::Text, trimmed.to_string()));
        let ev = Event::Recalled { q, reply };
        check(b, &ev)?;
        let question = &b.current().questions[&q];
        let Event::Recalled { reply, .. } = &ev else {
            unreachable!()
        };
        Ok((!(question.recall_pending && question.reply == *reply)).then_some(ev))
    })?;
    Ok(ok(format!("{q} RECALLED"), None))
}

/// Update an open question's recommended pick and/or confidence percentage (`QUESTION_PICK`),
/// idempotent when both values are unchanged.
pub fn write_pick(
    store: &Store,
    q: QId,
    pick: Option<&str>,
    sure: Option<u8>,
) -> Result<Outcome, CmdError> {
    if pick.is_none() && sure.is_none() {
        return usage(format!(
            "usage: estado pick {q} [\"new pick\"] --sure 0-100 (provide a new pick, --sure, or both)"
        ));
    }
    let now = crate::clock::now();
    let mut final_sure = 0u8;
    store.transact_opt_at(&now, |b| {
        let plan = b.current();
        open_question(plan, q)?;
        let existing = plan.questions[&q].pick.as_ref();
        let next_text = match pick {
            Some(t) => t.to_string(),
            None => match existing {
                Some((_, p)) => p.clone(),
                None => {
                    return usage(format!(
                        "{q} has no pick yet; provide both a recommendation and --sure"
                    ));
                }
            },
        };
        let next_sure = match sure {
            Some(s) => s,
            None => match existing {
                Some((s, _)) => *s,
                None => {
                    return usage(format!("{q} has no confidence yet; provide --sure 0-100"));
                }
            },
        };
        let ev = Event::Pick {
            q,
            sure: next_sure,
            text: next_text.clone(),
        };
        check(b, &ev)?;
        final_sure = next_sure;
        let same = existing == Some(&(next_sure, next_text));
        Ok((!same).then_some(ev))
    })?;
    Ok(ok(format!("{q} PICK {final_sure}%"), None))
}

/// Resolve the acting agent handle from an explicit flag/env value, falling back to the sole
/// active agent in solo mode (returns `None` when 0 agents are registered or ambiguous when 2+
/// are active and no explicit handle was given).
pub fn resolve_actor(board: &Board, explicit: Option<&str>) -> Result<Option<String>, CmdError> {
    if let Some(raw) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        if !board.agents.is_empty() {
            let info = board.resolve_agent(raw).map_err(CmdError::Usage)?;
            return Ok(Some(info.handle.clone()));
        }
        let clean = crate::agents::strip_at(raw).to_ascii_lowercase();
        if crate::agents::is_valid_handle(&clean) {
            return Ok(Some(clean));
        }
        return usage(format!("invalid agent handle {raw:?}"));
    }
    let active = board.active_agents();
    if active.len() == 1 {
        return Ok(Some(active[0].handle.clone()));
    }
    Ok(None)
}

/// Require an acting agent handle (for verbs like `lock`, `offer`, `accept`, `master --take`).
pub fn require_actor(board: &Board, explicit: Option<&str>) -> Result<String, CmdError> {
    if let Some(h) = resolve_actor(board, explicit)? {
        return Ok(h);
    }
    let active = board.active_agents();
    if active.is_empty() {
        return usage(
            "no active agent registered yet; run `estado join <tool>` or pass `--as <handle>`",
        );
    }
    let list: Vec<&str> = active.iter().map(|a| a.handle.as_str()).collect();
    usage(format!(
        "multiple agents active ({}); pass `--as <handle>` or set ESTADO_AGENT",
        list.join(", ")
    ))
}

pub fn checked_append_lines(
    b: &Board,
    stamp: &str,
    evs: Vec<Event>,
) -> Result<(Vec<String>, Option<String>), CmdError> {
    let mut sim = b.clone();
    let mut lines = Vec::new();
    let mut warning = None;
    for ev in evs {
        if let Some(w) = check(&sim, &ev)?
            && warning.is_none()
        {
            warning = Some(w);
        }
        let line = crate::format::render_entry(stamp, ev.name(), &ev.args());
        sim.push(&crate::format::parse_line(&line));
        lines.push(line);
    }
    Ok((lines, warning))
}

/// Remove any cached `.estado/turn/agent-<session_id>` handle mapping so hooks re-read the
/// updated handle after manual `estado join --handle` or `estado leave`.
pub fn clear_agent_cache(root: &std::path::Path, session_id: &str) {
    if session_id.is_empty() {
        return;
    }
    let sanitized: String = session_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let path = root
        .join(crate::project::DIR)
        .join("turn")
        .join(format!("agent-{sanitized}"));
    let _ = std::fs::remove_file(path);
}

/// Register (or refresh) an agent in the project roster. If the session already has an active
/// registration with matching tool/mode, this is idempotent and returns its existing handle.
pub fn write_agent_join(
    store: &Store,
    tool: &str,
    session_id: &str,
    mode: Option<crate::agents::DeliveryMode>,
    folder: Option<&str>,
    preferred_handle: Option<&str>,
) -> Result<(String, String, bool), CmdError> {
    let tool = word("tool", tool)?.to_ascii_lowercase();
    let session_id = word("session id", session_id)?;
    let mode = mode.unwrap_or_else(|| crate::agents::DeliveryMode::default_for_tool(&tool));
    let out = store.transact_many_stamped(|b, stamp| {
        if preferred_handle.is_none()
            && let Some(existing) = b.agent_by_session(&session_id)
            && existing.active
            && existing.tool == tool
            && existing.mode == mode
        {
            let is_master = b.master.as_deref() == Some(existing.handle.as_str());
            return Ok((
                Vec::new(),
                (existing.handle.clone(), existing.color.clone(), is_master),
            ));
        }

        let (handle, color) = if let Some(pref) = preferred_handle {
            let h = crate::agents::strip_at(pref.trim()).to_ascii_lowercase();
            if !crate::agents::is_valid_handle(&h) {
                return usage(format!("invalid agent handle {pref:?}"));
            }
            if let Some(cur) = b.agents.get(&h)
                && cur.active
                && cur.session_id != session_id
            {
                return usage(format!(
                    "handle @{h} is already active under another session; pick a different --handle or leave @{h} first"
                ));
            }
            let color = b
                .agents
                .get(&h)
                .map(|a| a.color.clone())
                .unwrap_or_else(|| b.allocate_agent(&tool, &session_id).1);
            (h, color)
        } else if let Some(existing) = b.agent_by_session(&session_id) {
            (existing.handle.clone(), existing.color.clone())
        } else {
            b.allocate_agent(&tool, &session_id)
        };

        let will_be_master = b.master.is_none() || b.master.as_deref() == Some(handle.as_str());
        let ev = Event::AgentJoin {
            handle: handle.clone(),
            tool,
            color: color.clone(),
            mode,
            session_id: session_id.clone(),
            folder: folder.map(String::from),
        };
        let (lines, _) = checked_append_lines(b, stamp, vec![ev])?;
        Ok((lines, (handle, color, will_be_master)))
    })?;
    clear_agent_cache(&store.root, &session_id);
    Ok(out)
}

/// Mark an agent as inactive and release its claims, locks, and master role.
pub fn write_agent_leave(
    store: &Store,
    target: Option<&str>,
    explicit_actor: Option<&str>,
    reason: Option<&str>,
) -> Result<Outcome, CmdError> {
    let (outcome, left_sid) = store.transact_many_stamped(|b, stamp| {
        let handle = match target {
            Some(q) => b.resolve_agent(q).map_err(CmdError::Usage)?.handle.clone(),
            None => require_actor(b, explicit_actor)?,
        };
        let left_sid = b.agents.get(&handle).map(|a| a.session_id.clone());
        let ev = Event::AgentLeave {
            handle: handle.clone(),
            reason: reason.map(String::from),
        };
        let (lines, w) = checked_append_lines(b, stamp, vec![ev])?;
        Ok((lines, (ok(format!("@{handle} LEFT"), w), left_sid)))
    })?;
    if let Some(sid) = left_sid {
        clear_agent_cache(&store.root, &sid);
    }
    Ok(outcome)
}

fn clip_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Unilaterally take the project master role for the acting agent (resolving actor inside lock).
pub fn write_master_take(
    store: &Store,
    explicit_actor: Option<&str>,
    note: Option<&str>,
) -> Result<Outcome, CmdError> {
    store.transact_many_stamped(|b, stamp| {
        let target = require_actor(b, explicit_actor)?;
        plan_master_transfer(b, stamp, &target, note, Some(&target), None)
    })
}

/// Transfer or assign the single project master role (`AGENT_MASTER`), notifying
/// both the previous master (demotion notice) and the new master (when transferred by someone else).
pub fn write_master(
    store: &Store,
    target_query: &str,
    note: Option<&str>,
    by_actor: Option<&str>,
    from_client: Option<&str>,
) -> Result<Outcome, CmdError> {
    store.transact_many_stamped(|b, stamp| {
        plan_master_transfer(b, stamp, target_query, note, by_actor, from_client)
    })
}

fn plan_master_transfer(
    b: &Board,
    stamp: &str,
    target_query: &str,
    note: Option<&str>,
    by_actor: Option<&str>,
    from_client: Option<&str>,
) -> Result<(Vec<String>, Outcome), CmdError> {
    let info = b.resolve_agent(target_query).map_err(CmdError::Usage)?;
    if !info.active {
        return usage(format!(
            "agent @{} has left and cannot be made master",
            info.handle
        ));
    }
    let target = info.handle.clone();
    let prev = b.master.clone();
    let trimmed_note = note.map(str::trim).filter(|s| !s.is_empty());
    // Idempotent no-op when already master with no new handoff note.
    if prev.as_deref() == Some(target.as_str()) && trimmed_note.is_none() {
        return Ok((Vec::new(), ok(format!("MASTER @{target}"), None)));
    }
    let actor = by_actor
        .and_then(|a| b.resolve_agent(a).ok().map(|x| x.handle.clone()))
        .or_else(|| by_actor.map(|a| crate::agents::strip_at(a).to_ascii_lowercase()));

    let mut evs = vec![Event::AgentMaster {
        handle: target.clone(),
        note: trimmed_note.map(String::from),
    }];
    let mut next_m = b.alloc_m();
    let note_suffix = trimmed_note
        .map(|n| {
            let safe = clip_utf8(n, MAX_TEXT.saturating_sub(512));
            format!(" — handoff note: {safe}")
        })
        .unwrap_or_default();

    // Notify previous master so it steps down cleanly if it later wakes up / recovers quota.
    if let Some(old) = prev.as_deref()
        && old != target
        && actor.as_deref() != Some(old)
    {
        evs.push(Event::Message {
            m: next_m,
            target: None,
            to: Some(old.to_string()),
            by: actor.clone(),
            text: format!(
                "Master role transferred to @{target}{note_suffix}. You are now a worker; do not claim master unless reassigned."
            ),
            from: from_client.map(String::from),
        });
        next_m = crate::ids::MId(next_m.0 + 1);
    }

    // Notify the new master if someone else transferred master to it.
    if actor.as_deref() != Some(target.as_str()) {
        let who = actor
            .as_deref()
            .map(|a| format!("@{a}"))
            .unwrap_or_else(|| "The user".to_string());
        evs.push(Event::Message {
            m: next_m,
            target: None,
            to: Some(target.clone()),
            by: actor,
            text: format!(
                "{who} made you project master{note_suffix}. Run `estado status` or `estado handoff` for full context."
            ),
            from: from_client.map(String::from),
        });
    }

    let (lines, w) = checked_append_lines(b, stamp, evs)?;
    let out = match prev.as_deref() {
        Some(old) if old != target => format!("MASTER @{target} (was @{old})"),
        _ => format!("MASTER @{target}"),
    };
    Ok((lines, ok(out, w)))
}

/// Atomically start (and auto-claim when an agent identity is active) a task or subtask.
/// Hard-fails (exit 2) when another agent owns the task unless `force` is true, in which case
/// ownership is reassigned and a notice is delivered to the previous owner's inbox.
pub fn write_start_task(
    store: &Store,
    id: TaskId,
    expect: Option<&str>,
    explicit_actor: Option<&str>,
    force: bool,
) -> Result<Outcome, CmdError> {
    let expect_secs = match expect {
        Some(raw) => Some(crate::event::parse_duration_secs(raw).ok_or_else(|| {
            CmdError::Usage(format!(
                "invalid duration {raw:?}: use e.g. 30s, 15m, 1h30m (1s to 7d)"
            ))
        })?),
        None => None,
    };
    store.transact_many_stamped(|b, stamp| {
        live(b.current(), id)?;
        let task = b.current().task(id).expect("checked live");
        let actor = resolve_actor(b, explicit_actor)?;
        let existing_owner = task.owner.clone();

        if let Some(owner) = existing_owner.as_deref() {
            let is_mine = actor.as_deref() == Some(owner);
            if !is_mine && !force {
                return usage(format!(
                    "task {id} is claimed by @{owner}. Ask them with 'estado msg @{owner} \"can I take {id}?\"' or override with 'estado start {id} --force'."
                ));
            }
        }

        // If task is offered to a different agent and not forced, block unless overridden.
        if let Some(offer) = &task.offered_to
            && let Some(me) = actor.as_deref()
            && offer.to != me
            && !force
        {
            return usage(format!(
                "task {id} was offered to @{} by @{}. Ask them or override with 'estado start {id} --force'.",
                offer.to, offer.from
            ));
        }

        let mut evs = vec![Event::Start { id }];
        if let Some(secs) = expect_secs {
            evs.push(Event::Expect { id, secs });
        }
        if let Some(me) = actor.as_deref() {
            if existing_owner.as_deref() != Some(me) {
                evs.push(Event::TaskClaim {
                    id,
                    handle: me.to_string(),
                });
            }
            if force
                && let Some(prev) = existing_owner.as_deref()
                && prev != me
            {
                let m = b.alloc_m();
                evs.push(Event::Message {
                    m,
                    target: Some(EntityId::Task(id)),
                    to: Some(prev.to_string()),
                    by: Some(me.to_string()),
                    text: format!(
                        "Took over claim on task {id} with --force; please pause work on {id} to avoid collisions."
                    ),
                    from: None,
                });
            }
        } else if force
            && let Some(prev) = existing_owner.as_deref()
        {
            evs.push(Event::TaskRelease {
                id,
                handle: prev.to_string(),
            });
        }

        let (lines, w) = checked_append_lines(b, stamp, evs)?;
        let label = match actor.as_deref() {
            Some(me) if b.is_multi_agent() || existing_owner.is_some() => {
                format!("{id} IN_PROGRESS (@{me})")
            }
            _ => format!("{id} IN_PROGRESS"),
        };
        Ok((lines, ok(label, w)))
    })
}

/// Guard a mutating task lifecycle verb (`progress`, `done`, `stall`, `resume`, `fail`, `cancel`,
/// `delete`) against colliding with another agent's claim. Returns optional extra events (auto-claim
/// or `--force` takeover notice) to append alongside the primary event.
pub fn guard_task_owner(
    b: &Board,
    id: TaskId,
    explicit_actor: Option<&str>,
    force: bool,
    verb: &str,
    auto_claim: bool,
) -> Result<Vec<Event>, CmdError> {
    let Some(task) = b.current().task(id) else {
        return Ok(Vec::new());
    };
    let actor = resolve_actor(b, explicit_actor)?;
    let mut extra = Vec::new();
    if let Some(owner) = task.owner.as_deref() {
        let is_mine = actor.as_deref() == Some(owner);
        if !is_mine && !force {
            return usage(format!(
                "task {id} is claimed by @{owner}. Ask them with 'estado msg @{owner} \"...\"' or override with 'estado {verb} {id} ... --force'."
            ));
        }
        if !is_mine && force {
            let m = b.alloc_m();
            let who = actor
                .as_deref()
                .map(|a| format!("@{a}"))
                .unwrap_or_else(|| "Another agent".to_string());
            extra.push(Event::Message {
                m,
                target: Some(EntityId::Task(id)),
                to: Some(owner.to_string()),
                by: actor.clone(),
                text: format!("{who} ran `estado {verb} {id} --force` on your claimed task."),
                from: None,
            });
        }
    } else if auto_claim && let Some(me) = actor {
        extra.push(Event::TaskClaim { id, handle: me });
    }
    Ok(extra)
}

/// Release a task claim held by the acting agent (or force-release any owner).
pub fn write_release_task(
    store: &Store,
    id: TaskId,
    explicit_actor: Option<&str>,
    force: bool,
) -> Result<Outcome, CmdError> {
    store.transact_many_stamped(|b, stamp| {
        live(b.current(), id)?;
        let task = b.current().task(id).expect("checked live");
        let Some(owner) = task.owner.clone() else {
            return Ok((Vec::new(), ok(format!("{id} UNCLAIMED"), None)));
        };
        let actor = resolve_actor(b, explicit_actor)?;
        if actor.as_deref() != Some(owner.as_str()) && !force {
            return usage(format!(
                "task {id} is claimed by @{owner}; pass --force to release someone else's claim"
            ));
        }
        let ev = Event::TaskRelease {
            id,
            handle: owner.clone(),
        };
        let (lines, w) = checked_append_lines(b, stamp, vec![ev])?;
        Ok((lines, ok(format!("{id} RELEASED (was @{owner})"), w)))
    })
}

/// Offer/delegate a task to another agent (`TASK_OFFER` + directed `MESSAGE` for instant inbox wake).
pub fn write_offer_task(
    store: &Store,
    id: TaskId,
    to_query: &str,
    note: Option<&str>,
    explicit_actor: Option<&str>,
) -> Result<Outcome, CmdError> {
    write_offer_task_force(store, id, to_query, note, explicit_actor, false)
}

pub fn write_offer_task_force(
    store: &Store,
    id: TaskId,
    to_query: &str,
    note: Option<&str>,
    explicit_actor: Option<&str>,
    force: bool,
) -> Result<Outcome, CmdError> {
    store.transact_many_stamped(|b, stamp| {
        live(b.current(), id)?;
        let task = b.current().task(id).expect("checked live");
        if matches!(task.status, Status::Done | Status::Cancelled) {
            return usage(format!(
                "task {id} is already {:?} and cannot be offered",
                task.status
            ));
        }
        let from = require_actor(b, explicit_actor)?;
        if let Some(owner) = task.owner.as_deref()
            && owner != from
            && !force
        {
            return usage(format!(
                "task {id} is claimed by @{owner}; ask them to offer it or pass --force"
            ));
        }
        let target_info = b.resolve_agent(to_query).map_err(CmdError::Usage)?;
        if !target_info.active {
            return usage(format!(
                "agent @{} has left and cannot receive task offers",
                target_info.handle
            ));
        }
        let to = target_info.handle.clone();
        let is_pull = target_info.mode == crate::agents::DeliveryMode::Pull;
        if from == to {
            return usage("cannot offer a task to yourself");
        }
        let note_text = note.map(str::trim).filter(|s| !s.is_empty());
        let mut evs = vec![Event::TaskOffer {
            id,
            from: from.clone(),
            to: to.clone(),
            note: note_text.map(String::from),
        }];
        let m = b.alloc_m();
        let detail = note_text.map(|n| format!(": {n}")).unwrap_or_default();
        evs.push(Event::Message {
            m,
            target: Some(EntityId::Task(id)),
            to: Some(to.clone()),
            by: Some(from.clone()),
            text: format!(
                "Offered task {id} (\"{}\") to you{detail}. Accept with `estado accept {id}` (or `estado start {id}`).",
                task.title
            ),
            from: None,
        });
        let (lines, w) = checked_append_lines(b, stamp, evs)?;
        let mut msg = format!("{id} OFFERED -> @{to} ({m})");
        if is_pull {
            msg.push_str(
                " (pull agent, no live waiter; delivers on next tool/stop/prompt or nudge)",
            );
        }
        Ok((lines, ok(msg, w)))
    })
}

/// Accept a task (claiming and starting it atomically).
pub fn write_accept_task(
    store: &Store,
    id: TaskId,
    explicit_actor: Option<&str>,
    force: bool,
) -> Result<Outcome, CmdError> {
    store.transact_many_stamped(|b, stamp| {
        live(b.current(), id)?;
        let task = b.current().task(id).expect("checked live");
        let me = require_actor(b, explicit_actor)?;
        let existing_owner = task.owner.clone();
        if let Some(offer) = &task.offered_to
            && offer.to != me
            && !force
        {
            return usage(format!(
                "task {id} was offered to @{} (not @{me}); pass --force to accept anyway",
                offer.to
            ));
        }
        if let Some(owner) = existing_owner.as_deref()
            && owner != me
            && task
                .offered_to
                .as_ref()
                .is_none_or(|o| o.to != me || o.from != owner)
            && !force
        {
            return usage(format!(
                "task {id} is claimed by @{owner}. Ask them to offer it or override with --force."
            ));
        }
        let mut evs = vec![Event::TaskClaim {
            id,
            handle: me.clone(),
        }];
        if task.status != Status::InProgress {
            evs.push(Event::Start { id });
        }
        let mut next_m = b.alloc_m();
        if let Some(offer) = &task.offered_to {
            evs.push(Event::Message {
                m: next_m,
                target: Some(EntityId::Task(id)),
                to: Some(offer.from.clone()),
                by: Some(me.clone()),
                text: format!("Accepted task {id} (\"{}\") and started work.", task.title),
                from: None,
            });
            next_m = crate::ids::MId(next_m.0 + 1);
        }
        if force
            && let Some(prev) = existing_owner.as_deref()
            && prev != me
            && task.offered_to.as_ref().is_none_or(|o| o.from != prev)
        {
            evs.push(Event::Message {
                m: next_m,
                target: Some(EntityId::Task(id)),
                to: Some(prev.to_string()),
                by: Some(me.clone()),
                text: format!(
                    "Took over task {id} via `estado accept --force`; please pause work on {id}."
                ),
                from: None,
            });
        }
        let (lines, w) = checked_append_lines(b, stamp, evs)?;
        Ok((lines, ok(format!("{id} ACCEPTED by @{me}"), w)))
    })
}

/// Acquire an advisory lock on `resource`. Hard-fails (exit 2) when another agent holds it
/// unless `force` is true (which reassigns and notifies the previous holder's inbox).
pub fn write_lock(
    store: &Store,
    resource: &str,
    reason: Option<&str>,
    explicit_actor: Option<&str>,
    force: bool,
) -> Result<Outcome, CmdError> {
    let resource = word("resource", resource)?;
    store.transact_many_stamped(|b, stamp| {
        let me = require_actor(b, explicit_actor)?;
        let prev = b.locks.get(&resource).cloned();
        if let Some(lock) = &prev
            && lock.owner != me
            && !force
        {
            let why = lock
                .reason
                .as_deref()
                .map(|r| format!(" (\"{r}\")"))
                .unwrap_or_default();
            return usage(format!(
                "resource {resource:?} is locked by @{}{why}. Ask them with 'estado msg @{} \"done with {resource}?\"' or override with 'estado lock {resource} --force'.",
                lock.owner, lock.owner
            ));
        }
        let mut evs = vec![Event::ResourceLock {
            resource: resource.clone(),
            handle: me.clone(),
            reason: reason.map(String::from),
        }];
        if force
            && let Some(lock) = &prev
            && lock.owner != me
        {
            let m = b.alloc_m();
            evs.push(Event::Message {
                m,
                target: None,
                to: Some(lock.owner.clone()),
                by: Some(me.clone()),
                text: format!(
                    "Took over lock on {resource:?} with --force; check before modifying {resource}."
                ),
                from: None,
            });
        }
        let (lines, w) = checked_append_lines(b, stamp, evs)?;
        Ok((lines, ok(format!("LOCKED {resource} (@{me})"), w)))
    })
}

/// Release an advisory lock on `resource`.
pub fn write_unlock(
    store: &Store,
    resource: &str,
    explicit_actor: Option<&str>,
    force: bool,
) -> Result<Outcome, CmdError> {
    let resource = word("resource", resource)?;
    store.transact_many_stamped(|b, stamp| {
        let Some(lock) = b.locks.get(&resource).cloned() else {
            return Ok((Vec::new(), ok(format!("UNLOCKED {resource}"), None)));
        };
        let actor = resolve_actor(b, explicit_actor)?;
        if actor.as_deref() != Some(lock.owner.as_str()) && !force {
            return usage(format!(
                "resource {resource:?} is locked by @{}; pass --force to unlock someone else's lock",
                lock.owner
            ));
        }
        let ev = Event::ResourceUnlock {
            resource: resource.clone(),
            handle: lock.owner.clone(),
        };
        let (lines, w) = checked_append_lines(b, stamp, vec![ev])?;
        Ok((lines, ok(format!("UNLOCKED {resource}"), w)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_actor_rejects_unknown_explicit_once_roster_exists() {
        let empty = Board::new();
        assert_eq!(
            resolve_actor(&empty, Some("agy-fox")).unwrap().as_deref(),
            Some("agy-fox")
        );

        let log = "\
2026-12-10T10:00:00Z AGENT_JOIN agy-fox antigravity sky push s1 \"/p\"
2026-12-10T10:01:00Z AGENT_JOIN agy-owl antigravity emerald push s2 \"/p\"
";
        let board = crate::replay::replay(&crate::format::parse_all(log));
        assert_eq!(
            resolve_actor(&board, Some("@agy-fox")).unwrap().as_deref(),
            Some("agy-fox")
        );
        // Unknown handle must error instead of fabricating a phantom handle.
        let err = resolve_actor(&board, Some("ghost-wolf")).unwrap_err();
        assert!(err.to_string().contains("unknown agent"), "{err}");
        // Ambiguous tool shorthand must also error.
        let err = resolve_actor(&board, Some("@agy")).unwrap_err();
        assert!(err.to_string().contains("ambiguous"), "{err}");
    }

    #[test]
    fn write_agent_join_clears_stale_turn_agent_cache() {
        let d = tempfile::tempdir().unwrap();
        let root = crate::project::init(d.path()).unwrap();
        let store = Store::new(root.clone());
        let turn_dir = root.join(".estado/turn");
        std::fs::create_dir_all(&turn_dir).unwrap();
        let cache = turn_dir.join("agent-sess-1");
        std::fs::write(&cache, "agy-old").unwrap();
        assert!(cache.exists());

        let (handle, _, _) =
            write_agent_join(&store, "antigravity", "sess-1", None, None, Some("agy-new")).unwrap();
        assert_eq!(handle, "agy-new");
        assert!(
            !cache.exists(),
            "stale agent cache must be cleared on write_agent_join"
        );
    }
}
