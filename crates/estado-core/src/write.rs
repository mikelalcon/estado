//! Core event validation and client-safe write verbs (messages and question replies).

use crate::event::{Event, ReplyKind, Stall};
use crate::ids::{EntityId, QId, TaskId};
use crate::replay::{Board, Plan, QState, Status};
use crate::store::{CmdError, Store};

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
            target, text, from, ..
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
        Event::MessageReply { m, text } => {
            if !board.messages.contains_key(m) {
                return usage(format!("unknown message {m}"));
            }
            if text.trim().is_empty() || text.len() > MAX_TEXT {
                return usage("the reply must be 1 byte to 16 KiB of text");
            }
            None
        }
        Event::MessageDelivered { m } => {
            match board.messages.get(m) {
                None => return usage(format!("unknown message {m}")),
                Some(x) if x.delivered => return usage(format!("{m} was delivered already")),
                Some(_) => {}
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
    store.transact(|b| {
        let m = b.alloc_m();
        let ev = Event::Message {
            m,
            target,
            text: text.to_string(),
            from: from.map(String::from),
        };
        check(b, &ev)?;
        Ok((ev, ok(format!("{m} SENT"), None)))
    })
}

/// Set a task or subtask's priority (`TASK_PRIORITY ID Pn`), idempotent when unchanged.
/// Used by both CLI and `estado-server`.
pub fn write_task_priority(store: &Store, id: TaskId, p: u8) -> Result<Outcome, CmdError> {
    let now = crate::clock::now();
    store.transact_opt_at(&now, |b| {
        let ev = Event::TaskPriority { id, p };
        check(b, &ev)?;
        let same = b
            .current()
            .task(id)
            .is_some_and(|t| t.priority == Some(p));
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
