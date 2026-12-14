//! Typed events: the meaning of a parsed log entry.

use crate::agents::{DeliveryMode, is_valid_color, is_valid_handle};
use crate::format::{Entry, Token};
use crate::ids::{DId, EntityId, MId, QId, TaskId};

/// Why a task is stalled: waiting for a question, or a free-text reason.
#[derive(Clone, Debug, PartialEq)]
pub enum Stall {
    Question(QId),
    Text(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    NewTask {
        id: TaskId,
        title: String,
    },
    Rename {
        id: TaskId,
        title: String,
    },
    Start {
        id: TaskId,
    },
    Progress {
        id: TaskId,
        pct: u8,
        msg: String,
        slow: Option<String>,
    },
    Stall {
        id: TaskId,
        on: Stall,
    },
    Resume {
        id: TaskId,
        msg: Option<String>,
    },
    Done {
        id: TaskId,
        msg: Option<String>,
    },
    Fail {
        id: TaskId,
        reason: String,
    },
    Cancel {
        id: TaskId,
        reason: String,
    },
    Delete {
        id: TaskId,
        reason: Option<String>,
    },
    Committed {
        id: TaskId,
        sha: String,
    },
    NoCommit {
        id: TaskId,
        reason: Option<String>,
    },
    Pushed {
        id: TaskId,
        target: String,
    },
    Pr {
        id: TaskId,
        pr: String,
    },
    Clean {
        reason: Option<String>,
    },
    Ask {
        q: QId,
        task: Option<TaskId>,
        text: String,
    },
    Answer {
        q: QId,
        summary: String,
    },
    Retire {
        q: QId,
        why: String,
    },
    /// The user, in the viewer, asked for the question again (`reply` none) or answered it
    /// there; the agent confirms the reply in chat before recording the answer.
    Recalled {
        q: QId,
        reply: Option<(ReplyKind, String)>,
    },
    Delivered {
        q: QId,
    },
    Decide {
        d: DId,
        q: Option<QId>,
        task: Option<TaskId>,
        text: String,
    },
    Session {
        agent: String,
        id: String,
        folder: Option<String>,
    },
    Described {
        id: TaskId,
        text: String,
    },
    Context {
        id: TaskId,
        text: String,
    },
    /// Expected working duration for a task or subtask, in seconds (1s..=7d).
    Expect {
        id: TaskId,
        secs: u64,
    },
    /// Task or subtask priority: 0 (P0: urgent/critical) to 3 (P3: low); latest wins.
    TaskPriority {
        id: TaskId,
        p: u8,
    },
    DetailOn {
        reason: Option<String>,
    },
    DetailOff {
        reason: Option<String>,
    },
    /// An alternative a decision did not take, and why (they add up, in order).
    DecisionAlt {
        d: DId,
        text: String,
    },
    /// Full background and reasoning for a decision (latest wins).
    DecisionBody {
        d: DId,
        text: String,
    },
    /// The asking agent's pick for an open question and how sure it is (latest wins).
    Pick {
        q: QId,
        sure: u8,
        text: String,
    },
    /// A choice offered with an open question (they add up, in order).
    QOption {
        q: QId,
        text: String,
    },
    /// Why the question is asked (latest wins).
    Why {
        q: QId,
        text: String,
    },
    /// How urgent an answer is, 0 (P0: nothing can move) to 3 (P3: can wait); latest wins.
    Priority {
        q: QId,
        p: u8,
    },
    /// A message from the user (or another agent) to an agent (survives `CLEAN_TASKS` until delivered).
    Message {
        m: MId,
        /// Optional entity thread this message belongs to (task, question, or decision).
        target: Option<EntityId>,
        /// Optional recipient agent handle (`@codex-otter`); `None` routes to the current master.
        to: Option<String>,
        /// Optional sender agent handle when sent agent-to-agent (`from:@agy-squirrel`); `None` = human.
        by: Option<String>,
        text: String,
        /// The client it came from, when not the local viewer.
        from: Option<String>,
    },
    /// The message reached the agent.
    MessageDelivered {
        m: MId,
        /// Optional handle of the agent that received it.
        by: Option<String>,
    },
    /// An agent's answer to a message (they add up, in order).
    MessageReply {
        m: MId,
        /// Optional handle of the replying agent (`@agy-squirrel`).
        by: Option<String>,
        text: String,
    },
    /// An agent joined or updated its registration in the project roster.
    AgentJoin {
        handle: String,
        tool: String,
        color: String,
        mode: DeliveryMode,
        session_id: String,
        folder: Option<String>,
    },
    /// An agent left the project roster (releases its claims/locks).
    AgentLeave {
        handle: String,
        reason: Option<String>,
    },
    /// Transfer or claim the project's single master (coordinator) role.
    AgentMaster {
        handle: String,
        note: Option<String>,
    },
    /// An agent claimed ownership of a task or subtask.
    TaskClaim {
        id: TaskId,
        handle: String,
    },
    /// An agent released ownership of a task or subtask.
    TaskRelease {
        id: TaskId,
        handle: String,
    },
    /// One agent offered/delegated a task or subtask to another agent.
    TaskOffer {
        id: TaskId,
        from: String,
        to: String,
        note: Option<String>,
    },
    /// An agent acquired an advisory lock on a named resource or path.
    ResourceLock {
        resource: String,
        handle: String,
        reason: Option<String>,
    },
    /// An agent released a resource lock.
    ResourceUnlock {
        resource: String,
        handle: String,
    },
    /// One line on what the project is (latest wins); survives `CLEAN_TASKS`.
    About {
        text: String,
    },
    /// Project display name (latest wins); survives `CLEAN_TASKS`.
    ProjectName {
        text: String,
    },
    /// Written by `estado import` only: history after this line is reconstructed.
    BackfillStart {
        note: String,
    },
    BackfillEnd {
        count: u32,
    },
}

/// Every event spelling the log may contain (spec 5.4).
pub const EVENT_NAMES: &[&str] = &[
    "NEW_TASK",
    "NEW_SUBTASK",
    "UPDATE_TASK",
    "UPDATE_SUBTASK",
    "TASK_STARTED",
    "SUBTASK_STARTED",
    "TASK_PROGRESS",
    "SUBTASK_PROGRESS",
    "TASK_STALLED",
    "SUBTASK_STALLED",
    "TASK_RESUMED",
    "SUBTASK_RESUMED",
    "TASK_DONE",
    "SUBTASK_DONE",
    "TASK_FAILED",
    "SUBTASK_FAILED",
    "TASK_CANCELLED",
    "SUBTASK_CANCELLED",
    "DELETE_TASK",
    "DELETE_SUBTASK",
    "TASK_COMMITTED",
    "SUBTASK_COMMITTED",
    "TASK_NO_COMMIT",
    "SUBTASK_NO_COMMIT",
    "TASK_PUSHED",
    "SUBTASK_PUSHED",
    "TASK_PR",
    "SUBTASK_PR",
    "TASK_DESCRIBED",
    "SUBTASK_DESCRIBED",
    "TASK_CONTEXT",
    "SUBTASK_CONTEXT",
    "TASK_EXPECT",
    "SUBTASK_EXPECT",
    "TASK_PRIORITY",
    "SUBTASK_PRIORITY",
    "TASK_CLAIM",
    "SUBTASK_CLAIM",
    "TASK_RELEASE",
    "SUBTASK_RELEASE",
    "TASK_OFFER",
    "SUBTASK_OFFER",
    "RESOURCE_LOCK",
    "RESOURCE_UNLOCK",
    "AGENT_JOIN",
    "AGENT_LEAVE",
    "AGENT_MASTER",
    "DETAIL_ON",
    "DETAIL_OFF",
    "PROJECT_ABOUT",
    "PROJECT_NAME",
    "CLEAN_TASKS",
    "OPEN_QUESTION",
    "QUESTION_ANSWERED",
    "QUESTION_RETIRED",
    "QUESTION_RECALLED",
    "QUESTION_DELIVERED",
    "QUESTION_PICK",
    "MESSAGE",
    "MESSAGE_DELIVERED",
    "MESSAGE_REPLY",
    "DECISION_ALT",
    "DECISION_BODY",
    "QUESTION_OPTION",
    "QUESTION_WHY",
    "QUESTION_PRIORITY",
    "DECISION",
    "SESSION",
    "BACKFILL_START",
    "BACKFILL_END",
];

fn word(s: impl ToString) -> Token {
    Token::Word(s.to_string())
}

fn text(s: &str) -> Token {
    Token::Text(s.to_string())
}

/// Pick the `TASK_X` or `SUBTASK_X` spelling by the id.
fn pick(id: &TaskId, task: &'static str, sub: &'static str) -> &'static str {
    if id.is_sub() { sub } else { task }
}

impl Event {
    pub fn name(&self) -> &'static str {
        match self {
            Event::NewTask { id, .. } if id.is_sub() => "NEW_SUBTASK",
            Event::NewTask { .. } => "NEW_TASK",
            Event::Rename { id, .. } if id.is_sub() => "UPDATE_SUBTASK",
            Event::Rename { .. } => "UPDATE_TASK",
            Event::Delete { id, .. } if id.is_sub() => "DELETE_SUBTASK",
            Event::Delete { .. } => "DELETE_TASK",
            Event::Start { id } => pick(id, "TASK_STARTED", "SUBTASK_STARTED"),
            Event::Progress { id, .. } => pick(id, "TASK_PROGRESS", "SUBTASK_PROGRESS"),
            Event::Stall { id, .. } => pick(id, "TASK_STALLED", "SUBTASK_STALLED"),
            Event::Resume { id, .. } => pick(id, "TASK_RESUMED", "SUBTASK_RESUMED"),
            Event::Done { id, .. } => pick(id, "TASK_DONE", "SUBTASK_DONE"),
            Event::Fail { id, .. } => pick(id, "TASK_FAILED", "SUBTASK_FAILED"),
            Event::Cancel { id, .. } => pick(id, "TASK_CANCELLED", "SUBTASK_CANCELLED"),
            Event::Committed { id, .. } => pick(id, "TASK_COMMITTED", "SUBTASK_COMMITTED"),
            Event::NoCommit { id, .. } => pick(id, "TASK_NO_COMMIT", "SUBTASK_NO_COMMIT"),
            Event::Pushed { id, .. } => pick(id, "TASK_PUSHED", "SUBTASK_PUSHED"),
            Event::Pr { id, .. } => pick(id, "TASK_PR", "SUBTASK_PR"),
            Event::Described { id, .. } => pick(id, "TASK_DESCRIBED", "SUBTASK_DESCRIBED"),
            Event::Context { id, .. } => pick(id, "TASK_CONTEXT", "SUBTASK_CONTEXT"),
            Event::Expect { id, .. } => pick(id, "TASK_EXPECT", "SUBTASK_EXPECT"),
            Event::TaskPriority { id, .. } => pick(id, "TASK_PRIORITY", "SUBTASK_PRIORITY"),
            Event::TaskClaim { id, .. } => pick(id, "TASK_CLAIM", "SUBTASK_CLAIM"),
            Event::TaskRelease { id, .. } => pick(id, "TASK_RELEASE", "SUBTASK_RELEASE"),
            Event::TaskOffer { id, .. } => pick(id, "TASK_OFFER", "SUBTASK_OFFER"),
            Event::ResourceLock { .. } => "RESOURCE_LOCK",
            Event::ResourceUnlock { .. } => "RESOURCE_UNLOCK",
            Event::AgentJoin { .. } => "AGENT_JOIN",
            Event::AgentLeave { .. } => "AGENT_LEAVE",
            Event::AgentMaster { .. } => "AGENT_MASTER",
            Event::DetailOn { .. } => "DETAIL_ON",
            Event::DetailOff { .. } => "DETAIL_OFF",
            Event::About { .. } => "PROJECT_ABOUT",
            Event::ProjectName { .. } => "PROJECT_NAME",
            Event::Clean { .. } => "CLEAN_TASKS",
            Event::Ask { .. } => "OPEN_QUESTION",
            Event::Answer { .. } => "QUESTION_ANSWERED",
            Event::Retire { .. } => "QUESTION_RETIRED",
            Event::Recalled { .. } => "QUESTION_RECALLED",
            Event::Delivered { .. } => "QUESTION_DELIVERED",
            Event::Pick { .. } => "QUESTION_PICK",
            Event::Message { .. } => "MESSAGE",
            Event::MessageDelivered { .. } => "MESSAGE_DELIVERED",
            Event::MessageReply { .. } => "MESSAGE_REPLY",
            Event::DecisionAlt { .. } => "DECISION_ALT",
            Event::DecisionBody { .. } => "DECISION_BODY",
            Event::QOption { .. } => "QUESTION_OPTION",
            Event::Why { .. } => "QUESTION_WHY",
            Event::Priority { .. } => "QUESTION_PRIORITY",
            Event::Decide { .. } => "DECISION",
            Event::Session { .. } => "SESSION",
            Event::BackfillStart { .. } => "BACKFILL_START",
            Event::BackfillEnd { .. } => "BACKFILL_END",
        }
    }

    pub fn args(&self) -> Vec<Token> {
        let opt_text = |v: &mut Vec<Token>, o: &Option<String>| {
            if let Some(s) = o {
                v.push(text(s));
            }
        };
        match self {
            Event::NewTask { id, title } | Event::Rename { id, title } => {
                vec![word(id), text(title)]
            }
            Event::Described { id, text: t } | Event::Context { id, text: t } => {
                vec![word(id), text(t)]
            }
            Event::Expect { id, secs } => vec![word(id), word(format!("{secs}s"))],
            Event::TaskPriority { id, p } => vec![word(id), word(format!("P{p}"))],
            Event::DetailOn { reason } | Event::DetailOff { reason } => {
                let mut v = vec![];
                opt_text(&mut v, reason);
                v
            }
            Event::About { text: t } | Event::ProjectName { text: t } => vec![text(t)],
            Event::Start { id } => vec![word(id)],
            Event::Progress { id, pct, msg, slow } => {
                let mut v = vec![word(id), word(format!("{pct}%")), text(msg)];
                opt_text(&mut v, slow);
                v
            }
            Event::Stall { id, on } => vec![
                word(id),
                match on {
                    Stall::Question(q) => word(q),
                    Stall::Text(t) => text(t),
                },
            ],
            Event::Resume { id, msg: o } | Event::Done { id, msg: o } => {
                let mut v = vec![word(id)];
                opt_text(&mut v, o);
                v
            }
            Event::Delete { id, reason } | Event::NoCommit { id, reason } => {
                let mut v = vec![word(id)];
                opt_text(&mut v, reason);
                v
            }
            Event::Fail { id, reason } | Event::Cancel { id, reason } => {
                vec![word(id), text(reason)]
            }
            Event::Committed { id, sha: w }
            | Event::Pushed { id, target: w }
            | Event::Pr { id, pr: w } => {
                vec![word(id), word(w)]
            }
            Event::Clean { reason } => {
                let mut v = vec![];
                opt_text(&mut v, reason);
                v
            }
            Event::Ask { q, task, text: t } => {
                let mut v = vec![word(q)];
                if let Some(task) = task {
                    v.push(word(task));
                }
                v.push(text(t));
                v
            }
            Event::Answer { q, summary: t } | Event::Retire { q, why: t } => {
                vec![word(q), text(t)]
            }
            Event::Recalled { q, reply } => {
                let mut v = vec![word(q)];
                if let Some((k, t)) = reply {
                    v.extend([word(k.word()), text(t)]);
                }
                v
            }
            Event::Delivered { q } => vec![word(q)],
            Event::Pick { q, sure, text: t } => vec![word(q), word(format!("{sure}%")), text(t)],
            Event::QOption { q, text: t } | Event::Why { q, text: t } => vec![word(q), text(t)],
            Event::Priority { q, p } => vec![word(q), word(format!("P{p}"))],
            Event::DecisionAlt { d, text: t } | Event::DecisionBody { d, text: t } => {
                vec![word(d), text(t)]
            }
            Event::Message {
                m,
                target,
                to,
                by,
                text: t,
                from,
            } => {
                let mut v = vec![word(m)];
                if let Some(by) = by {
                    v.push(word(format!("from:@{by}")));
                }
                if let Some(to) = to {
                    v.push(word(format!("@{to}")));
                }
                if let Some(target) = target {
                    v.push(word(target));
                }
                v.push(text(t));
                opt_text(&mut v, from);
                v
            }
            Event::MessageDelivered { m, by } => {
                let mut v = vec![word(m)];
                if let Some(by) = by {
                    v.push(word(format!("@{by}")));
                }
                v
            }
            Event::MessageReply { m, by, text: t } => {
                let mut v = vec![word(m)];
                if let Some(by) = by {
                    v.push(word(format!("@{by}")));
                }
                v.push(text(t));
                v
            }
            Event::AgentJoin {
                handle,
                tool,
                color,
                mode,
                session_id,
                folder,
            } => {
                let mut v = vec![
                    word(handle),
                    word(tool),
                    word(color),
                    word(mode.word()),
                    word(session_id),
                ];
                opt_text(&mut v, folder);
                v
            }
            Event::AgentLeave { handle, reason } => {
                let mut v = vec![word(handle)];
                opt_text(&mut v, reason);
                v
            }
            Event::AgentMaster { handle, note } => {
                let mut v = vec![word(handle)];
                opt_text(&mut v, note);
                v
            }
            Event::TaskClaim { id, handle } | Event::TaskRelease { id, handle } => {
                vec![word(id), word(handle)]
            }
            Event::TaskOffer { id, from, to, note } => {
                let mut v = vec![word(id), word(from), word(to)];
                opt_text(&mut v, note);
                v
            }
            Event::ResourceLock {
                resource,
                handle,
                reason,
            } => {
                let mut v = vec![word(resource), word(handle)];
                opt_text(&mut v, reason);
                v
            }
            Event::ResourceUnlock { resource, handle } => vec![word(resource), word(handle)],
            Event::Decide {
                d,
                q,
                task,
                text: t,
            } => {
                let mut v = vec![word(d)];
                if let Some(q) = q {
                    v.push(word(q));
                }
                if let Some(task) = task {
                    v.push(word(task));
                }
                v.push(text(t));
                v
            }
            Event::Session { agent, id, folder } => {
                let mut v = vec![word(agent), word(id)];
                opt_text(&mut v, folder);
                v
            }
            Event::BackfillStart { note } => vec![text(note)],
            Event::BackfillEnd { count } => vec![word(count)],
        }
    }

    /// Interpret an entry. `None` for unknown names or arguments of the wrong shape.
    pub fn from_entry(e: &Entry) -> Option<Event> {
        // Both spellings mean the same: fold SUBTASK into TASK.
        let name = e.event.replacen("SUBTASK", "TASK", 1);
        let mut a = Args(&e.args);
        let ev =
            match name.as_str() {
                "NEW_TASK" => Event::NewTask {
                    id: a.id()?,
                    title: a.text()?,
                },
                "UPDATE_TASK" => Event::Rename {
                    id: a.id()?,
                    title: a.text()?,
                },
                "TASK_STARTED" => Event::Start { id: a.id()? },
                "TASK_PROGRESS" => Event::Progress {
                    id: a.id()?,
                    pct: a.pct()?,
                    msg: a.text()?,
                    slow: a.opt_text(),
                },
                "TASK_STALLED" => {
                    let id = a.id()?;
                    let on = match a.q() {
                        Some(q) => Stall::Question(q),
                        None => Stall::Text(a.text()?),
                    };
                    Event::Stall { id, on }
                }
                "TASK_RESUMED" => Event::Resume {
                    id: a.id()?,
                    msg: a.opt_text(),
                },
                "TASK_DONE" => Event::Done {
                    id: a.id()?,
                    msg: a.opt_text(),
                },
                "TASK_FAILED" => Event::Fail {
                    id: a.id()?,
                    reason: a.text()?,
                },
                "TASK_CANCELLED" => Event::Cancel {
                    id: a.id()?,
                    reason: a.text()?,
                },
                "DELETE_TASK" => Event::Delete {
                    id: a.id()?,
                    reason: a.opt_text(),
                },
                "TASK_COMMITTED" => Event::Committed {
                    id: a.id()?,
                    sha: a.word()?,
                },
                "TASK_NO_COMMIT" => Event::NoCommit {
                    id: a.id()?,
                    reason: a.opt_text(),
                },
                "TASK_PUSHED" => Event::Pushed {
                    id: a.id()?,
                    target: a.word()?,
                },
                "TASK_PR" => Event::Pr {
                    id: a.id()?,
                    pr: a.word()?,
                },
                "TASK_DESCRIBED" => Event::Described {
                    id: a.id()?,
                    text: a.text()?,
                },
                "TASK_CONTEXT" => Event::Context {
                    id: a.id()?,
                    text: a.text()?,
                },
                "TASK_EXPECT" => Event::Expect {
                    id: a.id()?,
                    secs: parse_duration_secs(&a.word()?)?,
                },
                "TASK_PRIORITY" => Event::TaskPriority {
                    id: a.id()?,
                    p: parse_priority(&a.word()?)?,
                },
                "TASK_CLAIM" => {
                    let id = a.id()?;
                    let handle = a.word()?;
                    is_valid_handle(&handle).then_some(Event::TaskClaim { id, handle })?
                }
                "TASK_RELEASE" => {
                    let id = a.id()?;
                    let handle = a.word()?;
                    is_valid_handle(&handle).then_some(Event::TaskRelease { id, handle })?
                }
                "TASK_OFFER" => {
                    let id = a.id()?;
                    let from = a.word()?;
                    let to = a.word()?;
                    let note = a.opt_text();
                    (is_valid_handle(&from) && is_valid_handle(&to))
                        .then_some(Event::TaskOffer { id, from, to, note })?
                }
                "RESOURCE_LOCK" => {
                    let resource = a.word()?;
                    let handle = a.word()?;
                    let reason = a.opt_text();
                    (!resource.is_empty() && is_valid_handle(&handle)).then_some(
                        Event::ResourceLock {
                            resource,
                            handle,
                            reason,
                        },
                    )?
                }
                "RESOURCE_UNLOCK" => {
                    let resource = a.word()?;
                    let handle = a.word()?;
                    (!resource.is_empty() && is_valid_handle(&handle))
                        .then_some(Event::ResourceUnlock { resource, handle })?
                }
                "AGENT_JOIN" => {
                    let handle = a.word()?;
                    let tool = a.word()?;
                    let color = a.word()?;
                    let mode = DeliveryMode::parse(&a.word()?)?;
                    let session_id = a.word()?;
                    let folder = a.opt_text();
                    (is_valid_handle(&handle) && is_valid_color(&color)).then_some(
                        Event::AgentJoin {
                            handle,
                            tool,
                            color,
                            mode,
                            session_id,
                            folder,
                        },
                    )?
                }
                "AGENT_LEAVE" => {
                    let handle = a.word()?;
                    let reason = a.opt_text();
                    is_valid_handle(&handle).then_some(Event::AgentLeave { handle, reason })?
                }
                "AGENT_MASTER" => {
                    let handle = a.word()?;
                    let note = a.opt_text();
                    is_valid_handle(&handle).then_some(Event::AgentMaster { handle, note })?
                }
                "DETAIL_ON" => Event::DetailOn {
                    reason: a.opt_text(),
                },
                "DETAIL_OFF" => Event::DetailOff {
                    reason: a.opt_text(),
                },
                "PROJECT_ABOUT" => Event::About { text: a.text()? },
                "PROJECT_NAME" => Event::ProjectName { text: a.text()? },
                "CLEAN_TASKS" => Event::Clean {
                    reason: a.opt_text(),
                },
                "OPEN_QUESTION" => Event::Ask {
                    q: a.q()?,
                    task: a.id(),
                    text: a.text()?,
                },
                "QUESTION_ANSWERED" => Event::Answer {
                    q: a.q()?,
                    summary: a.text()?,
                },
                "QUESTION_RETIRED" => Event::Retire {
                    q: a.q()?,
                    why: a.text()?,
                },
                "QUESTION_RECALLED" => Event::Recalled {
                    q: a.q()?,
                    reply: match a.word() {
                        Some(k) => Some((ReplyKind::parse(&k)?, a.text()?)),
                        None => None,
                    },
                },
                "QUESTION_DELIVERED" => Event::Delivered { q: a.q()? },
                "QUESTION_PICK" => Event::Pick {
                    q: a.q()?,
                    sure: a.pct()?,
                    text: a.text()?,
                },
                "QUESTION_OPTION" => Event::QOption {
                    q: a.q()?,
                    text: a.text()?,
                },
                "QUESTION_WHY" => Event::Why {
                    q: a.q()?,
                    text: a.text()?,
                },
                "MESSAGE" => {
                    let m = a.word_as()?;
                    // Optional routing/entity words before the text:
                    // - `from:@handle` = sending agent (agent-to-agent)
                    // - `@handle` = recipient agent
                    // - `EntityId` = task, question, or decision anchor
                    // - early lines carried a legacy label (`focus` or `idea`) which is ignored.
                    let mut target = None;
                    let mut to = None;
                    let mut by = None;
                    while let Some(w) = a.word() {
                        if let Some(h) = w.strip_prefix("from:@") {
                            if by.is_some() || !is_valid_handle(h) {
                                return None;
                            }
                            by = Some(h.to_string());
                        } else if let Some(h) = w.strip_prefix('@') {
                            if to.is_some() || !is_valid_handle(h) {
                                return None;
                            }
                            to = Some(h.to_string());
                        } else if let Ok(ent) = w.parse::<EntityId>() {
                            if target.is_some() {
                                return None;
                            }
                            target = Some(ent);
                        } else if matches!(w.as_str(), "focus" | "idea") {
                            // Legacy label from early log versions.
                        } else {
                            return None;
                        }
                    }
                    Event::Message {
                        m,
                        target,
                        to,
                        by,
                        text: a.text()?,
                        from: a.opt_text(),
                    }
                }
                "MESSAGE_DELIVERED" => {
                    let m = a.word_as()?;
                    let by = match a.word() {
                        Some(w) => {
                            let h = w.strip_prefix('@')?;
                            Some(is_valid_handle(h).then(|| h.to_string())?)
                        }
                        None => None,
                    };
                    Event::MessageDelivered { m, by }
                }
                "MESSAGE_REPLY" => {
                    let m = a.word_as()?;
                    let by = match a.word() {
                        Some(w) => {
                            let h = w.strip_prefix('@')?;
                            Some(is_valid_handle(h).then(|| h.to_string())?)
                        }
                        None => None,
                    };
                    Event::MessageReply {
                        m,
                        by,
                        text: a.text()?,
                    }
                }
                "DECISION_ALT" => Event::DecisionAlt {
                    d: a.d()?,
                    text: a.text()?,
                },
                "DECISION_BODY" => Event::DecisionBody {
                    d: a.d()?,
                    text: a.text()?,
                },
                "QUESTION_PRIORITY" => Event::Priority {
                    q: a.q()?,
                    p: parse_priority(&a.word()?)?,
                },
                "DECISION" => Event::Decide {
                    d: a.d()?,
                    q: a.q(),
                    task: a.id(),
                    text: a.text()?,
                },
                "SESSION" => Event::Session {
                    agent: a.word()?,
                    id: a.word()?,
                    folder: a.opt_text(),
                },
                "BACKFILL_START" => Event::BackfillStart { note: a.text()? },
                "BACKFILL_END" => Event::BackfillEnd {
                    count: a.word_as()?,
                },
                _ => return None,
            };
        a.0.is_empty().then_some(ev)
    }
}

/// A cursor over the arguments; each `opt`-style accessor consumes only on a shape match.
struct Args<'a>(&'a [Token]);

impl Args<'_> {
    fn take<T>(&mut self, f: impl FnOnce(&Token) -> Option<T>) -> Option<T> {
        let (first, rest) = self.0.split_first()?;
        let v = f(first)?;
        self.0 = rest;
        Some(v)
    }

    fn word(&mut self) -> Option<String> {
        self.take(|t| match t {
            Token::Word(w) => Some(w.clone()),
            Token::Text(_) => None,
        })
    }

    fn text(&mut self) -> Option<String> {
        self.take(|t| match t {
            Token::Text(s) => Some(s.clone()),
            Token::Word(_) => None,
        })
    }

    fn opt_text(&mut self) -> Option<String> {
        self.text()
    }

    fn word_as<T: std::str::FromStr>(&mut self) -> Option<T> {
        self.take(|t| match t {
            Token::Word(w) => w.parse().ok(),
            Token::Text(_) => None,
        })
    }

    fn id(&mut self) -> Option<TaskId> {
        self.word_as()
    }

    fn q(&mut self) -> Option<QId> {
        self.word_as()
    }

    fn d(&mut self) -> Option<DId> {
        self.word_as()
    }

    fn pct(&mut self) -> Option<u8> {
        self.take(|t| match t {
            Token::Word(w) => {
                let digits = w.strip_suffix('%')?;
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                Some(digits.parse::<u64>().map_or(100, |n| n.min(100)) as u8)
            }
            Token::Text(_) => None,
        })
    }
}

/// Parse a human duration (`30s`, `15m`, `1h`, `1h30m`, `2d`) into seconds (1..=604800).
pub fn parse_duration_secs(raw: &str) -> Option<u64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut total: u64 = 0;
    while i < bytes.len() {
        let start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == start || i >= bytes.len() {
            return None;
        }
        let n: u64 = s[start..i].parse().ok()?;
        let mult: u64 = match bytes[i] {
            b's' | b'S' => 1,
            b'm' | b'M' => 60,
            b'h' | b'H' => 3600,
            b'd' | b'D' => 86_400,
            _ => return None,
        };
        i += 1;
        total = total.checked_add(n.checked_mul(mult)?)?;
    }
    (1..=604_800).contains(&total).then_some(total)
}

/// Format seconds as a short duration (`45s`, `15m`, `1h 30m`, `2d`).
pub fn format_duration(secs: u64) -> String {
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        let h = secs / 3600;
        let m = (secs % 3600) / 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {m}m")
        }
    } else {
        let d = secs / 86_400;
        let h = (secs % 86_400) / 3600;
        if h == 0 {
            format!("{d}d")
        } else {
            format!("{d}d {h}h")
        }
    }
}

/// `P0`..`P3` (or `p2`, or a bare `0`..`3`) as 0..=3.
pub fn parse_priority(s: &str) -> Option<u8> {
    let n = s.strip_prefix(['P', 'p']).unwrap_or(s);
    match n.parse::<u8>() {
        Ok(p) if p <= 3 && !n.starts_with('+') => Some(p),
        _ => None,
    }
}

/// How the user replied to a question from the viewer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplyKind {
    /// Took the agent's pick.
    Accept,
    /// Chose one of the offered options.
    Choose,
    /// Turned the agent's pick down.
    Reject,
    /// Answered in the user's own words (typed or dictated).
    Text,
}

impl ReplyKind {
    pub fn word(self) -> &'static str {
        match self {
            ReplyKind::Accept => "accept",
            ReplyKind::Choose => "option",
            ReplyKind::Reject => "reject",
            ReplyKind::Text => "text",
        }
    }

    pub fn parse(s: &str) -> Option<ReplyKind> {
        match s {
            "accept" => Some(ReplyKind::Accept),
            "option" => Some(ReplyKind::Choose),
            "reject" => Some(ReplyKind::Reject),
            "text" => Some(ReplyKind::Text),
            _ => None,
        }
    }
}
