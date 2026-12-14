//! Replay parsed log lines into a `Board`: plans, tasks, questions, decisions, sessions.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::agents::{DeliveryMode, allocate_handle_and_color, resolve_handle};
use crate::event::{Event, ReplyKind, Stall};
use crate::format::{LogLine, render_entry};
use crate::ids::{DId, EntityId, MId, QId, TaskId};

type Ts = jiff::Timestamp;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Defined,
    InProgress,
    Stalled,
    Done,
    Failed,
    Cancelled,
}

/// A pending task delegation offer from one agent to another.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskOffer {
    pub from: String,
    pub to: String,
    pub note: Option<String>,
    pub at: Ts,
}

/// An agent registered in the project roster (`AGENT_JOIN` / `AGENT_LEAVE`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentInfo {
    pub handle: String,
    pub tool: String,
    pub color: String,
    pub mode: DeliveryMode,
    pub session_id: String,
    pub folder: Option<String>,
    pub active: bool,
    pub joined_at: Ts,
    pub last_seen: Ts,
}

/// An advisory lock held by an agent on a named resource or path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourceLock {
    pub resource: String,
    pub owner: String,
    pub reason: Option<String>,
    pub at: Ts,
}

/// One reply to a message, optionally tagged with the replying agent handle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageReplyEntry {
    pub at: Ts,
    pub by: Option<String>,
    pub text: String,
}

#[derive(Clone, Debug)]
pub struct Task {
    pub id: TaskId,
    pub title: String,
    pub status: Status,
    pub pct: Option<u8>,
    pub msg: Option<String>,
    pub slow: Option<String>,
    pub stall: Option<Stall>,
    pub deleted: bool,
    pub commits: Vec<String>,
    pub no_commit: bool,
    pub pushed: Option<String>,
    pub pr: Option<String>,
    /// The task's brief (detail mode); the latest one wins.
    pub description: Option<String>,
    /// Context notes (detail mode), oldest first.
    pub context: Vec<(Ts, String)>,
    /// Expected working duration in seconds (latest `TASK_EXPECT` wins).
    pub expect_secs: Option<u64>,
    /// Priority: 0 (P0: urgent/critical) to 3 (P3: low); latest `TASK_PRIORITY` wins.
    pub priority: Option<u8>,
    /// Handle of the agent currently owning/claiming this task (cleared on done/cancel/delete/release).
    pub owner: Option<String>,
    /// Pending delegation offer for this task (cleared on claim/done/cancel/delete).
    pub offered_to: Option<TaskOffer>,
    /// Timestamp when the task last entered `IN_PROGRESS` (None when not in progress).
    pub active_since: Option<Ts>,
    pub created: Ts,
    pub updated: Ts,
}

#[derive(Clone, Debug, PartialEq)]
pub enum QState {
    Open,
    Answered(String),
    Retired(String),
}

#[derive(Clone, Debug)]
pub struct Question {
    pub q: QId,
    pub task: Option<TaskId>,
    pub text: String,
    pub state: QState,
    pub asked: Ts,
    /// The user asked (in the viewer) for this question to be asked again, and it was not delivered yet.
    pub recall_pending: bool,
    /// With `recall_pending`: the reply the user gave in the viewer, if any.
    pub reply: Option<(crate::event::ReplyKind, String)>,
    /// The asking agent's pick and how sure it is, 0-100 (latest `QUESTION_PICK`).
    pub pick: Option<(u8, String)>,
    /// Every pick/confidence update on this question, in order.
    pub pick_history: Vec<(Ts, u8, String)>,
    /// Choices offered with the question, in order.
    pub options: Vec<String>,
    /// Why it is asked (latest `QUESTION_WHY`).
    pub why: Option<String>,
    /// 0 (P0, nothing can move) to 3 (P3, can wait); latest `QUESTION_PRIORITY`.
    pub priority: Option<u8>,
    /// When the question was answered or retired.
    pub resolved_at: Option<Ts>,
    /// Every viewer reply sent on this question, in order.
    pub reply_history: Vec<(Ts, ReplyKind, String)>,
}

#[derive(Clone, Debug)]
pub struct Decision {
    pub d: DId,
    pub q: Option<QId>,
    pub task: Option<TaskId>,
    pub text: String,
    /// Full self-contained explanation and reasoning (latest `DECISION_BODY`).
    pub body: Option<String>,
    pub at: Ts,
    /// Alternatives not taken, each with why not.
    pub alts: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Session {
    pub agent: String,
    pub id: String,
    pub folder: Option<String>,
    pub at: Ts,
}

/// One log line as shown in the timeline. `event` is `None` for unknown or malformed lines.
#[derive(Clone, Debug)]
pub struct TimelineItem {
    pub at: Option<Ts>,
    pub event: Option<Event>,
    pub raw: String,
    /// True strictly between `BACKFILL_START` and `BACKFILL_END`.
    pub reconstructed: bool,
}

#[derive(Clone, Debug)]
pub struct Plan {
    pub number: usize,
    pub started: Option<Ts>,
    pub ended: Option<Ts>,
    pub end_reason: Option<String>,
    pub tasks: BTreeMap<TaskId, Task>,
    pub questions: BTreeMap<QId, Question>,
    pub decisions: Vec<Decision>,
    pub sessions: Vec<Session>,
    pub timeline: Vec<TimelineItem>,
}

/// A message from the user (or another agent) to an agent.
#[derive(Clone, Debug)]
pub struct Message {
    pub m: MId,
    /// Optional entity this conversation thread is anchored to (task, question, decision).
    pub target: Option<EntityId>,
    /// Optional target agent handle (`None` routes to the current master).
    pub to: Option<String>,
    /// Optional sender agent handle (`Some(...)` = agent-to-agent, `None` = human).
    pub by: Option<String>,
    pub text: String,
    pub from: Option<String>,
    pub at: Ts,
    pub delivered: bool,
    pub delivered_by: Option<String>,
    /// The agents' answers, in order.
    pub replies: Vec<MessageReplyEntry>,
}

#[derive(Clone, Debug)]
pub struct Board {
    pub plans: Vec<Plan>,
    pub last_at: Option<Ts>,
    /// Detail mode: a project setting, it survives `CLEAN_TASKS`.
    pub detail: bool,
    /// What the project is, in one line (latest `PROJECT_ABOUT`); survives `CLEAN_TASKS`.
    pub about: Option<String>,
    /// The project's display name (latest `PROJECT_NAME`); survives `CLEAN_TASKS`.
    pub name: Option<String>,
    /// Messages from the user or peer agents, by id; they survive `CLEAN_TASKS`.
    pub messages: BTreeMap<MId, Message>,
    /// Registered agents in this project, by handle; survives `CLEAN_TASKS`.
    pub agents: BTreeMap<String, AgentInfo>,
    /// Handle of the current master (coordinator) agent; survives `CLEAN_TASKS`.
    pub master: Option<String>,
    /// Latest master handoff note, if any.
    pub master_note: Option<(Ts, String)>,
    /// Active advisory resource locks, by resource name; survives `CLEAN_TASKS`.
    pub locks: BTreeMap<String, ResourceLock>,
    max_m: u32,
    max_task: u32,
    max_sub: HashMap<u32, u32>,
    max_q: u32,
    max_d: u32,
    in_backfill: bool,
}

impl Plan {
    fn new(number: usize, started: Option<Ts>) -> Plan {
        Plan {
            number,
            started,
            ended: None,
            end_reason: None,
            tasks: BTreeMap::new(),
            questions: BTreeMap::new(),
            decisions: Vec::new(),
            sessions: Vec::new(),
            timeline: Vec::new(),
        }
    }

    /// Deleted, or a subtask of a deleted parent.
    fn hidden(&self, t: &Task) -> bool {
        t.deleted
            || t.id
                .parent()
                .is_some_and(|p| self.tasks.get(&p).is_some_and(|p| p.deleted))
    }

    /// The task, or `None` if it does not exist or was deleted (with its parent).
    pub fn task(&self, id: TaskId) -> Option<&Task> {
        self.tasks.get(&id).filter(|t| !self.hidden(t))
    }

    pub fn visible_tasks(&self) -> Vec<&Task> {
        self.tasks.values().filter(|t| !self.hidden(t)).collect()
    }

    pub fn children(&self, parent: u32) -> Vec<&Task> {
        self.tasks
            .values()
            .filter(|t| !self.hidden(t) && t.id.task == parent && t.id.is_sub())
            .collect()
    }

    /// Own last progress percent; else the share of live subtasks that are done.
    pub fn pct(&self, id: TaskId) -> Option<u8> {
        let task = self.task(id)?;
        if task.pct.is_some() {
            return task.pct;
        }
        if id.is_sub() {
            return None;
        }
        let live: Vec<_> = self
            .children(id.task)
            .into_iter()
            .filter(|t| t.status != Status::Cancelled)
            .collect();
        if live.is_empty() {
            return None;
        }
        let done = live.iter().filter(|t| t.status == Status::Done).count();
        Some(((done * 100 + live.len() / 2) / live.len()) as u8)
    }

    /// Stalled on a question that has since been answered or retired.
    pub fn ready_to_resume(&self, id: TaskId) -> bool {
        let Some(task) = self.task(id) else {
            return false;
        };
        match (&task.status, &task.stall) {
            (Status::Stalled, Some(Stall::Question(q))) => self
                .questions
                .get(q)
                .is_some_and(|question| question.state != QState::Open),
            _ => false,
        }
    }

    /// A leaf counts as one unit of work: a subtask whose parent is not cancelled, or a task
    /// with no non-cancelled subtasks. Cancelled tasks are never leaves.
    pub fn is_leaf(&self, t: &Task) -> bool {
        let cancelled = |t: &Task| t.status == Status::Cancelled;
        if cancelled(t) {
            return false;
        }
        match t.id.parent() {
            Some(p) => !self.tasks.get(&p).is_some_and(cancelled),
            None => self.children(t.id.task).into_iter().all(cancelled),
        }
    }

    /// A finished leaf with no commit that was not marked as needing none.
    pub fn needs_commit(&self, t: &Task) -> bool {
        t.status == Status::Done && t.commits.is_empty() && !t.no_commit && self.is_leaf(t)
    }

    /// (done, total) over leaves. Deleted tasks are ignored.
    pub fn counts(&self) -> (usize, usize) {
        let mut done = 0;
        let mut total = 0;
        for t in self.visible_tasks() {
            if self.is_leaf(t) {
                total += 1;
                if t.status == Status::Done {
                    done += 1;
                }
            }
        }
        (done, total)
    }

    /// Open questions, most urgent first (P0 to P3, then no priority), then by id.
    pub fn open_questions(&self) -> Vec<&Question> {
        let mut open: Vec<&Question> = self
            .questions
            .values()
            .filter(|q| q.state == QState::Open)
            .collect();
        open.sort_by_key(|q| (q.priority.unwrap_or(4), q.q));
        open
    }

    /// Answered and retired questions, newest resolved first, then newest id first.
    pub fn resolved_questions(&self) -> Vec<&Question> {
        let mut resolved: Vec<&Question> = self
            .questions
            .values()
            .filter(|q| q.state != QState::Open)
            .collect();
        resolved.sort_by_key(|q| {
            (
                std::cmp::Reverse(q.resolved_at.unwrap_or(q.asked)),
                std::cmp::Reverse(q.q),
            )
        });
        resolved
    }

    /// Open questions whose recall is still waiting for delivery, in id order.
    pub fn pending_recalls(&self) -> Vec<&Question> {
        self.questions
            .values()
            .filter(|q| q.state == QState::Open && q.recall_pending)
            .collect()
    }
}

impl Board {
    pub fn current(&self) -> &Plan {
        self.plans.last().expect("plans is never empty")
    }

    pub fn alloc_task(&self, parent: Option<u32>) -> TaskId {
        match parent {
            None => TaskId::top(self.max_task + 1),
            Some(p) => TaskId::sub(p, self.max_sub.get(&p).copied().unwrap_or(0) + 1),
        }
    }

    pub fn alloc_q(&self) -> QId {
        QId(self.max_q + 1)
    }

    pub fn alloc_m(&self) -> MId {
        MId(self.max_m + 1)
    }

    /// Messages not delivered to an agent yet, in id order.
    pub fn pending_messages(&self) -> Vec<&Message> {
        self.messages.values().filter(|m| !m.delivered).collect()
    }

    /// True when `handle` should receive master-routed items (unaddressed messages & recalls).
    pub fn takes_master_items(&self, handle: Option<&str>) -> bool {
        match handle {
            None => true,
            Some(h) => self.master.as_deref() == Some(h) || self.master.is_none(),
        }
    }

    /// Pending messages intended for `handle` (explicitly addressed to it, or unaddressed when
    /// `handle` is the current master — or when no master is registered yet).
    pub fn pending_messages_for(&self, handle: &str) -> Vec<&Message> {
        let is_master = self.takes_master_items(Some(handle));
        self.messages
            .values()
            .filter(|m| !m.delivered)
            .filter(|m| match m.to.as_deref() {
                Some(to) => to == handle,
                None => is_master,
            })
            .collect()
    }

    /// Pending messages for an unscoped caller (`handle == None`): when agents are registered,
    /// never steal messages explicitly addressed to a specific `@peer`.
    pub fn pending_messages_unscoped(&self) -> Vec<&Message> {
        let protect_targeted = !self.agents.is_empty();
        self.messages
            .values()
            .filter(|m| !m.delivered)
            .filter(|m| !protect_targeted || m.to.is_none())
            .collect()
    }

    /// Active agents in handle order.
    pub fn active_agents(&self) -> Vec<&AgentInfo> {
        self.agents.values().filter(|a| a.active).collect()
    }

    /// True once 2 or more active agents are participating in this project.
    pub fn is_multi_agent(&self) -> bool {
        self.agents.values().filter(|a| a.active).count() >= 2
    }

    /// The current master agent, if any.
    pub fn master_agent(&self) -> Option<&AgentInfo> {
        self.master.as_deref().and_then(|h| self.agents.get(h))
    }

    /// Find an agent registered for a specific session id.
    pub fn agent_by_session(&self, session_id: &str) -> Option<&AgentInfo> {
        self.agents
            .values()
            .filter(|a| a.session_id == session_id)
            .max_by_key(|a| (a.active, a.last_seen))
    }

    /// Resolve a handle or `@tool` shorthand against the roster.
    pub fn resolve_agent(&self, query: &str) -> Result<&AgentInfo, String> {
        let handle = resolve_handle(&self.agents, |a| a.active, |a| a.tool.as_str(), query)?;
        Ok(&self.agents[handle])
    }

    /// Allocate a fresh collision-free `<tool>-<animal>` handle and color for a new session.
    pub fn allocate_agent(&self, tool: &str, session_id: &str) -> (String, String) {
        let used_handles: BTreeSet<String> = self.agents.keys().cloned().collect();
        let used_colors: BTreeSet<String> = self
            .agents
            .values()
            .filter(|a| a.active)
            .map(|a| a.color.clone())
            .collect();
        allocate_handle_and_color(tool, session_id, &used_handles, &used_colors)
    }

    pub fn alloc_d(&self) -> DId {
        DId(self.max_d + 1)
    }

    /// Remember every id an event mentions, so ids are never reused.
    fn note_ids(&mut self, ev: &Event) {
        if let Event::NewTask { id, .. } = ev {
            self.max_task = self.max_task.max(id.task);
            if let Some(sub) = id.sub {
                let m = self.max_sub.entry(id.task).or_insert(0);
                *m = (*m).max(sub);
            }
        }
        let (qs, d): (Vec<QId>, Option<DId>) = match ev {
            Event::Stall {
                on: Stall::Question(q),
                ..
            }
            | Event::Answer { q, .. }
            | Event::Retire { q, .. }
            | Event::Ask { q, .. } => (vec![*q], None),
            Event::Decide { d, q, .. } => (q.iter().copied().collect(), Some(*d)),
            _ => (vec![], None),
        };
        for q in qs {
            self.max_q = self.max_q.max(q.0);
        }
        if let Some(d) = d {
            self.max_d = self.max_d.max(d.0);
        }
    }
}

impl Plan {
    /// Apply an event to this plan; one naming something not in the plan changes nothing.
    fn apply(&mut self, ev: &Event, at: Ts) {
        match ev {
            Event::NewTask { id, title } => match self.tasks.get_mut(id) {
                Some(t) => {
                    t.title = title.clone();
                    t.updated = at;
                }
                None => {
                    self.tasks.insert(
                        *id,
                        Task {
                            id: *id,
                            title: title.clone(),
                            status: Status::Defined,
                            pct: None,
                            msg: None,
                            slow: None,
                            stall: None,
                            deleted: false,
                            commits: vec![],
                            no_commit: false,
                            pushed: None,
                            pr: None,
                            description: None,
                            context: vec![],
                            expect_secs: None,
                            priority: None,
                            owner: None,
                            offered_to: None,
                            active_since: None,
                            created: at,
                            updated: at,
                        },
                    );
                }
            },
            Event::Rename { id, title } => self.with_task(*id, at, |t| t.title = title.clone()),
            Event::Start { id } => self.with_task(*id, at, |t| {
                t.set_status(Status::InProgress);
                t.active_since = Some(at);
            }),
            Event::Progress { id, pct, msg, slow } => self.with_task(*id, at, |t| {
                if t.status != Status::InProgress {
                    t.active_since = Some(at);
                }
                t.set_status(Status::InProgress);
                t.pct = Some(*pct);
                t.msg = Some(msg.clone());
                t.slow = slow.clone();
            }),
            Event::Stall { id, on } => self.with_task(*id, at, |t| {
                t.set_status(Status::Stalled);
                t.active_since = None;
                t.stall = Some(on.clone());
            }),
            Event::Resume { id, msg } => self.with_task(*id, at, |t| {
                t.set_status(Status::InProgress);
                t.active_since = Some(at);
                if msg.is_some() {
                    t.msg = msg.clone();
                }
            }),
            Event::Done { id, msg } => self.with_task(*id, at, |t| {
                t.set_status(Status::Done);
                t.active_since = None;
                t.owner = None;
                t.offered_to = None;
                if msg.is_some() {
                    t.msg = msg.clone();
                }
            }),
            Event::Fail { id, reason } => self.with_task(*id, at, |t| {
                t.set_status(Status::Failed);
                t.active_since = None;
                t.owner = None;
                t.msg = Some(reason.clone());
            }),
            Event::Cancel { id, reason } => self.with_task(*id, at, |t| {
                t.set_status(Status::Cancelled);
                t.active_since = None;
                t.owner = None;
                t.offered_to = None;
                t.msg = Some(reason.clone());
            }),
            Event::Delete { id, .. } => self.with_task(*id, at, |t| {
                t.deleted = true;
                t.owner = None;
                t.offered_to = None;
            }),
            Event::Committed { id, sha } => {
                self.with_task(*id, at, |t| t.commits.push(sha.clone()))
            }
            Event::NoCommit { id, .. } => self.with_task(*id, at, |t| t.no_commit = true),
            Event::Pushed { id, target } => {
                self.with_task(*id, at, |t| t.pushed = Some(target.clone()))
            }
            Event::Pr { id, pr } => self.with_task(*id, at, |t| t.pr = Some(pr.clone())),
            Event::Described { id, text } => {
                self.with_task(*id, at, |t| t.description = Some(text.clone()))
            }
            Event::Context { id, text } => {
                self.with_task(*id, at, |t| t.context.push((at, text.clone())))
            }
            Event::Expect { id, secs } => self.with_task(*id, at, |t| t.expect_secs = Some(*secs)),
            Event::TaskPriority { id, p } => self.with_task(*id, at, |t| t.priority = Some(*p)),
            Event::TaskClaim { id, handle } => self.with_task(*id, at, |t| {
                t.owner = Some(handle.clone());
                t.offered_to = None;
            }),
            Event::TaskRelease { id, handle } => self.with_task(*id, at, |t| {
                if t.owner.as_deref() == Some(handle.as_str()) {
                    t.owner = None;
                }
            }),
            Event::TaskOffer { id, from, to, note } => self.with_task(*id, at, |t| {
                t.offered_to = Some(TaskOffer {
                    from: from.clone(),
                    to: to.clone(),
                    note: note.clone(),
                    at,
                });
            }),
            Event::DetailOn { .. }
            | Event::DetailOff { .. }
            | Event::About { .. }
            | Event::ProjectName { .. }
            | Event::Message { .. }
            | Event::MessageDelivered { .. }
            | Event::MessageReply { .. }
            | Event::AgentJoin { .. }
            | Event::AgentLeave { .. }
            | Event::AgentMaster { .. }
            | Event::ResourceLock { .. }
            | Event::ResourceUnlock { .. } => {}
            Event::Clean { .. } => {}
            Event::Ask { q, task, text } => {
                if self.questions.contains_key(q) {
                    return;
                }
                self.questions.insert(
                    *q,
                    Question {
                        q: *q,
                        task: *task,
                        text: text.clone(),
                        state: QState::Open,
                        asked: at,
                        recall_pending: false,
                        reply: None,
                        pick: None,
                        pick_history: Vec::new(),
                        options: Vec::new(),
                        why: None,
                        priority: None,
                        resolved_at: None,
                        reply_history: Vec::new(),
                    },
                );
            }
            Event::Priority { q, p } => {
                if let Some(x) = self.questions.get_mut(q) {
                    x.priority = Some(*p);
                }
            }
            Event::Pick { q, sure, text } => {
                if let Some(x) = self.questions.get_mut(q) {
                    x.pick = Some((*sure, text.clone()));
                    x.pick_history.push((at, *sure, text.clone()));
                }
            }
            Event::QOption { q, text } => {
                if let Some(x) = self.questions.get_mut(q) {
                    x.options.push(text.clone());
                }
            }
            Event::Why { q, text } => {
                if let Some(x) = self.questions.get_mut(q) {
                    x.why = Some(text.clone());
                }
            }
            Event::Answer { q, summary } => {
                if let Some(question) = self.questions.get_mut(q) {
                    question.state = QState::Answered(summary.clone());
                    question.resolved_at = Some(at);
                    question.recall_pending = false;
                    question.reply = None;
                }
            }
            Event::Retire { q, why } => {
                if let Some(question) = self.questions.get_mut(q) {
                    question.state = QState::Retired(why.clone());
                    question.resolved_at = Some(at);
                    question.recall_pending = false;
                    question.reply = None;
                }
            }
            Event::Recalled { q, reply } => {
                if let Some(question) = self.questions.get_mut(q) {
                    question.recall_pending = true;
                    question.reply = reply.clone();
                    if let Some((kind, text)) = reply {
                        question.reply_history.push((at, *kind, text.clone()));
                    }
                }
            }
            Event::Delivered { q } => {
                if let Some(question) = self.questions.get_mut(q) {
                    question.recall_pending = false;
                    question.reply = None;
                }
            }
            Event::Decide { d, q, task, text } => {
                self.decisions.push(Decision {
                    d: *d,
                    q: *q,
                    task: *task,
                    text: text.clone(),
                    body: None,
                    at,
                    alts: Vec::new(),
                });
            }
            Event::DecisionAlt { d, text } => {
                if let Some(x) = self.decisions.iter_mut().find(|x| x.d == *d) {
                    x.alts.push(text.clone());
                }
            }
            Event::DecisionBody { d, text } => {
                if let Some(x) = self.decisions.iter_mut().find(|x| x.d == *d) {
                    x.body = Some(text.clone());
                }
            }
            Event::Session { agent, id, folder } => {
                self.sessions.push(Session {
                    agent: agent.clone(),
                    id: id.clone(),
                    folder: folder.clone(),
                    at,
                });
            }
            Event::BackfillStart { .. } | Event::BackfillEnd { .. } => {}
        }
    }

    fn with_task(&mut self, id: TaskId, at: Ts, f: impl FnOnce(&mut Task)) {
        if let Some(t) = self.tasks.get_mut(&id) {
            f(t);
            t.updated = at;
        }
    }
}

impl Task {
    /// Last event wins; a stall reason only lives while the task is stalled.
    fn set_status(&mut self, status: Status) {
        self.status = status;
        if status != Status::Stalled {
            self.stall = None;
        }
    }
}

pub fn replay(lines: &[LogLine]) -> Board {
    let mut board = Board::new();
    for line in lines {
        board.push(line);
    }
    board
}

impl Board {
    pub fn new() -> Board {
        Board {
            plans: vec![Plan::new(1, None)],
            last_at: None,
            detail: false,
            about: None,
            name: None,
            messages: BTreeMap::new(),
            agents: BTreeMap::new(),
            master: None,
            master_note: None,
            locks: BTreeMap::new(),
            max_m: 0,
            max_task: 0,
            max_sub: HashMap::new(),
            max_q: 0,
            max_d: 0,
            in_backfill: false,
        }
    }

    /// Replay one more log line onto the board.
    pub fn push(&mut self, line: &LogLine) {
        let reconstructed = self.in_backfill;
        let entry = match line {
            LogLine::Comment(_) | LogLine::Blank => return,
            LogLine::Malformed(raw) => {
                self.plans
                    .last_mut()
                    .expect("plan")
                    .timeline
                    .push(TimelineItem {
                        at: None,
                        event: None,
                        raw: raw.clone(),
                        reconstructed,
                    });
                return;
            }
            LogLine::Entry(e) => e,
        };
        let event = Event::from_entry(entry);
        // Recall, human message, and delivery bookkeeping are viewer/waiter events, not agent activity.
        if !matches!(
            event,
            Some(
                Event::Recalled { .. }
                    | Event::Delivered { .. }
                    | Event::Message { by: None, .. }
                    | Event::MessageDelivered { .. }
            )
        ) {
            self.last_at = Some(entry.at);
        }
        let raw = render_entry(&entry.ts, &entry.event, &entry.args);
        if let Some(ev) = &event {
            self.note_ids(ev);
        }
        let plan = self.plans.last_mut().expect("plan");
        plan.started.get_or_insert(entry.at);
        if let Some(ev) = &event {
            plan.apply(ev, entry.at);
        }
        // The markers themselves are not reconstructed history.
        let marker = matches!(
            event,
            Some(Event::BackfillStart { .. } | Event::BackfillEnd { .. })
        );
        plan.timeline.push(TimelineItem {
            at: Some(entry.at),
            event: event.clone(),
            raw,
            reconstructed: reconstructed && !marker,
        });
        match event {
            Some(Event::DetailOn { .. }) => self.detail = true,
            Some(Event::DetailOff { .. }) => self.detail = false,
            Some(Event::About { text }) => self.about = Some(text),
            Some(Event::ProjectName { text }) => self.name = Some(text),
            Some(Event::Message {
                m,
                target,
                to,
                by,
                text,
                from,
            }) => {
                self.max_m = self.max_m.max(m.0);
                if let Some(h) = by.as_deref()
                    && let Some(a) = self.agents.get_mut(h)
                {
                    a.last_seen = entry.at;
                }
                self.messages.entry(m).or_insert(Message {
                    m,
                    target,
                    to,
                    by,
                    text,
                    from,
                    at: entry.at,
                    delivered: false,
                    delivered_by: None,
                    replies: Vec::new(),
                });
            }
            Some(Event::MessageReply { m, by, text }) => {
                if let Some(h) = by.as_deref()
                    && let Some(a) = self.agents.get_mut(h)
                {
                    a.last_seen = entry.at;
                }
                if let Some(x) = self.messages.get_mut(&m) {
                    x.replies.push(MessageReplyEntry {
                        at: entry.at,
                        by,
                        text,
                    });
                }
            }
            Some(Event::MessageDelivered { m, by }) => {
                if let Some(h) = by.as_deref()
                    && let Some(a) = self.agents.get_mut(h)
                {
                    a.last_seen = entry.at;
                }
                if let Some(x) = self.messages.get_mut(&m) {
                    x.delivered = true;
                    x.delivered_by = by;
                }
            }
            Some(Event::AgentJoin {
                handle,
                tool,
                color,
                mode,
                session_id,
                folder,
            }) => {
                let first_active = self.master.is_none();
                self.agents
                    .entry(handle.clone())
                    .and_modify(|a| {
                        a.tool = tool.clone();
                        a.color = color.clone();
                        a.mode = mode;
                        a.session_id = session_id.clone();
                        if folder.is_some() {
                            a.folder = folder.clone();
                        }
                        a.active = true;
                        a.last_seen = entry.at;
                    })
                    .or_insert(AgentInfo {
                        handle: handle.clone(),
                        tool,
                        color,
                        mode,
                        session_id,
                        folder,
                        active: true,
                        joined_at: entry.at,
                        last_seen: entry.at,
                    });
                if first_active {
                    self.master = Some(handle);
                }
            }
            Some(Event::AgentLeave { handle, .. }) => {
                if let Some(a) = self.agents.get_mut(&handle) {
                    a.active = false;
                    a.last_seen = entry.at;
                }
                if self.master.as_deref() == Some(handle.as_str()) {
                    // Auto-promote the next active agent (preferring Push waiters, then handle order)
                    // so unaddressed human messages and recalls are never blackholed when master leaves.
                    self.master = self
                        .agents
                        .values()
                        .filter(|a| a.active)
                        .min_by_key(|a| (a.mode != DeliveryMode::Push, a.handle.as_str()))
                        .map(|a| a.handle.clone());
                }
                // Release claims in current plan and locks held by this agent.
                if let Some(plan) = self.plans.last_mut() {
                    for t in plan.tasks.values_mut() {
                        if t.owner.as_deref() == Some(handle.as_str()) {
                            t.owner = None;
                        }
                    }
                }
                self.locks.retain(|_, l| l.owner != handle);
            }
            Some(Event::AgentMaster { handle, note }) => {
                if let Some(a) = self.agents.get_mut(&handle) {
                    a.active = true;
                    a.last_seen = entry.at;
                }
                self.master = Some(handle);
                if let Some(n) = note {
                    self.master_note = Some((entry.at, n));
                }
            }
            Some(Event::TaskClaim { handle, .. }) | Some(Event::TaskRelease { handle, .. }) => {
                if let Some(a) = self.agents.get_mut(&handle) {
                    a.last_seen = entry.at;
                }
            }
            Some(Event::TaskOffer { from, .. }) => {
                if let Some(a) = self.agents.get_mut(&from) {
                    a.last_seen = entry.at;
                }
            }
            Some(Event::ResourceLock {
                resource,
                handle,
                reason,
            }) => {
                if let Some(a) = self.agents.get_mut(&handle) {
                    a.last_seen = entry.at;
                }
                self.locks.insert(
                    resource.clone(),
                    ResourceLock {
                        resource,
                        owner: handle,
                        reason,
                        at: entry.at,
                    },
                );
            }
            Some(Event::ResourceUnlock { resource, handle }) => {
                if let Some(a) = self.agents.get_mut(&handle) {
                    a.last_seen = entry.at;
                }
                if self.locks.get(&resource).is_some_and(|l| l.owner == handle) {
                    self.locks.remove(&resource);
                }
            }
            Some(Event::BackfillStart { .. }) => self.in_backfill = true,
            Some(Event::BackfillEnd { .. }) => self.in_backfill = false,
            Some(Event::Clean { reason }) => {
                let plan = self.plans.last_mut().expect("plan");
                plan.ended = Some(entry.at);
                plan.end_reason = reason;
                let next = plan.number + 1;
                self.plans.push(Plan::new(next, Some(entry.at)));
            }
            _ => {}
        }
    }

    /// The project's display name: latest `PROJECT_NAME`, else the folder name.
    pub fn display_name(&self, root: &std::path::Path) -> String {
        self.name
            .clone()
            .unwrap_or_else(|| crate::project::name(root))
    }

    /// Messages anchored to a specific entity (task, question, or decision), in id order.
    pub fn messages_for(&self, target: EntityId) -> Vec<&Message> {
        self.messages
            .values()
            .filter(|m| m.target == Some(target))
            .collect()
    }
}

impl Default for Board {
    fn default() -> Self {
        Board::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{LogLine, parse_all, parse_line, render_entry};

    /// Join lines, each prefixed with a timestamp `2026-12-10T15:00:NN+01:00`.
    macro_rules! log {
        ($($line:expr),* $(,)?) => {{
            let lines: Vec<String> = vec![$($line),*].iter().enumerate()
                .map(|(i, l): (usize, &&str)| format!("2026-12-10T15:00:{:02}+01:00 {}", i, l))
                .collect();
            lines.join("\n")
        }};
    }

    fn board(text: &str) -> Board {
        replay(&parse_all(text))
    }

    fn id(s: &str) -> TaskId {
        s.parse().unwrap()
    }

    #[test]
    fn example_log_replays() {
        let b = replay(&parse_all(include_str!(
            "../../../tests/fixtures/example.log"
        )));
        let p = b.current();
        assert_eq!(p.task(TaskId::sub(9, 1)).unwrap().status, Status::Done);
        assert_eq!(
            p.task(TaskId::sub(9, 1)).unwrap().commits,
            vec!["a1b2c3d".to_string()]
        );
        assert_eq!(
            p.task(TaskId::sub(9, 2)).unwrap().status,
            Status::InProgress
        );
        assert!(matches!(&p.questions[&QId(3)].state, QState::Answered(s) if s == "zstd"));
        assert_eq!(p.decisions[0].d, DId(2));
        assert_eq!(p.sessions[0].agent, "claude");
        assert_eq!(
            p.sessions[0].folder.as_deref(),
            Some("/Users/alice/dev/voxel")
        );
        assert_eq!(b.alloc_task(None), TaskId::top(10));
        assert_eq!(b.alloc_task(Some(9)), TaskId::sub(9, 3));
        assert_eq!(b.alloc_q(), QId(4));
        assert_eq!(b.alloc_d(), DId(3));
        assert_eq!(p.pct(TaskId::top(9)), Some(50));
        assert_eq!(p.counts(), (1, 2));
    }

    #[test]
    fn ready_to_resume_after_answer() {
        let base = [
            r#"NEW_TASK 1 "a""#,
            r#"NEW_SUBTASK 1.1 "b""#,
            r#"OPEN_QUESTION Q1 1.1 "?""#,
            "SUBTASK_STALLED 1.1 Q1",
        ];
        let b = board(&log!(base[0], base[1], base[2], base[3]));
        assert!(!b.current().ready_to_resume(id("1.1")));
        let b = board(&log!(
            base[0],
            base[1],
            base[2],
            base[3],
            r#"QUESTION_ANSWERED Q1 "yes""#
        ));
        assert!(b.current().ready_to_resume(id("1.1")));
        let b = board(&log!(
            base[0],
            base[1],
            base[2],
            base[3],
            r#"QUESTION_ANSWERED Q1 "yes""#,
            "SUBTASK_RESUMED 1.1"
        ));
        let t = b.current().task(id("1.1")).unwrap();
        assert_eq!(t.status, Status::InProgress);
        assert!(t.stall.is_none());
        assert!(!b.current().ready_to_resume(id("1.1")));
    }

    #[test]
    fn clean_archives_and_ids_never_reuse() {
        let b = board(&log!(
            r#"NEW_TASK 1 "a""#,
            r#"OPEN_QUESTION Q1 "q""#,
            r#"CLEAN_TASKS "fresh""#
        ));
        assert_eq!(b.plans.len(), 2);
        assert_eq!(b.plans[0].end_reason.as_deref(), Some("fresh"));
        assert!(b.current().tasks.is_empty());
        assert!(b.current().open_questions().is_empty());
        assert_eq!(b.alloc_task(None), TaskId::top(2));
        assert_eq!(b.alloc_q(), QId(2));
        // the CLEAN_TASKS line belongs to the plan it closes
        assert_eq!(b.plans[0].timeline.len(), 3);
        assert!(b.current().timeline.is_empty());
    }

    #[test]
    fn tolerant_of_odd_input() {
        let text = format!(
            "garbage\n{}",
            log!(
                "FOO 1",
                "TASK_DONE 99",
                r#"NEW_TASK 1 "a""#,
                r#"NEW_SUBTASK 1.1 "b""#,
                "TASK_DONE 1",
                r#"TASK_PROGRESS 1 30% "x""#,
                "TASK_DONE 1.1",
                r#"NEW_TASK 1 "dup""#,
            )
        );
        let b = board(&text);
        let p = b.current();
        assert_eq!(p.timeline.len(), 9);
        let t = p.task(id("1")).unwrap();
        assert_eq!(t.status, Status::InProgress);
        assert_eq!(p.pct(id("1")), Some(30));
        assert_eq!(t.title, "dup");
        assert_eq!(p.task(id("1.1")).unwrap().status, Status::Done);
    }

    #[test]
    fn delete_hides_and_cancel_shows() {
        let b = board(&log!(
            r#"NEW_TASK 1 "a""#,
            r#"NEW_TASK 2 "b""#,
            r#"DELETE_TASK 1 "oops""#,
            r#"TASK_CANCELLED 2 "not needed""#
        ));
        let p = b.current();
        assert!(p.task(id("1")).is_none());
        let ids: Vec<_> = p.visible_tasks().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![id("2")]);
        assert_eq!(p.task(id("2")).unwrap().status, Status::Cancelled);
        assert_eq!(p.counts(), (0, 0));
        // a deleted id is still never handed out again
        assert_eq!(b.alloc_task(None), TaskId::top(3));
    }

    #[test]
    fn events_outside_the_current_plan_stay_in_the_timeline() {
        let b = board(&log!(
            r#"NEW_TASK 1 "a""#,
            "CLEAN_TASKS",
            "TASK_DONE 1",
            r#"OPEN_QUESTION Q1 1 "q""#
        ));
        assert!(b.current().tasks.is_empty());
        assert_eq!(b.current().timeline.len(), 2);
        assert_eq!(b.alloc_q(), QId(2));
    }

    #[test]
    fn questions_and_decisions_keep_foreign_links() {
        let b = board(&log!(
            r#"OPEN_QUESTION Q3 "old""#,
            "CLEAN_TASKS",
            r#"OPEN_QUESTION Q4 7 "linked to unknown task""#,
            r#"DECISION D1 Q3 7 "cites past plan""#,
        ));
        let p = b.current();
        assert_eq!(p.decisions.len(), 1);
        assert_eq!(p.decisions[0].q, Some(QId(3)));
        let open = p.open_questions();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].task, Some(id("7")));
    }

    #[test]
    fn delete_parent_hides_subtasks() {
        let b = board(&log!(
            r#"NEW_TASK 1 "a""#,
            r#"NEW_SUBTASK 1.1 "b""#,
            r#"NEW_TASK 2 "c""#,
            "SUBTASK_DONE 1.1",
            "DELETE_TASK 1",
        ));
        let p = b.current();
        assert!(p.task(id("1.1")).is_none());
        let ids: Vec<_> = p.visible_tasks().iter().map(|t| t.id).collect();
        assert_eq!(ids, vec![id("2")]);
        assert!(p.children(1).is_empty());
        assert_eq!(p.counts(), (0, 1));
    }

    #[test]
    fn is_leaf_rule() {
        let b = board(&log!(
            r#"NEW_TASK 1 "cancelled parent""#,
            r#"NEW_SUBTASK 1.1 "under cancelled""#,
            r#"TASK_CANCELLED 1 "no""#,
            r#"NEW_TASK 2 "parent""#,
            r#"NEW_SUBTASK 2.1 "live""#,
            r#"NEW_SUBTASK 2.2 "dead""#,
            r#"SUBTASK_CANCELLED 2.2 "no""#,
            r#"NEW_TASK 3 "solo""#,
            r#"NEW_TASK 4 "all subs cancelled""#,
            r#"NEW_SUBTASK 4.1 "x""#,
            r#"SUBTASK_CANCELLED 4.1 "no""#,
        ));
        let p = b.current();
        let leaf = |s: &str| p.is_leaf(p.task(id(s)).unwrap());
        assert!(!leaf("1") && !leaf("1.1"));
        assert!(!leaf("2") && leaf("2.1") && !leaf("2.2"));
        assert!(leaf("3"));
        assert!(leaf("4") && !leaf("4.1"));
    }

    #[test]
    fn counts_treat_all_cancelled_parent_as_leaf() {
        let b = board(&log!(
            r#"NEW_TASK 1 "a""#,
            r#"NEW_SUBTASK 1.1 "b""#,
            r#"NEW_SUBTASK 1.2 "c""#,
            "TASK_DONE 1",
            r#"SUBTASK_CANCELLED 1.1 "no""#,
            "DELETE_SUBTASK 1.2",
        ));
        assert_eq!(b.current().counts(), (1, 1));
    }

    #[test]
    fn cancelled_parent_keeps_subtasks_visible_but_uncounted() {
        let b = board(&log!(
            r#"NEW_TASK 1 "a""#,
            r#"NEW_SUBTASK 1.1 "b""#,
            "SUBTASK_DONE 1.1",
            r#"TASK_CANCELLED 1 "no""#,
        ));
        let p = b.current();
        assert!(p.task(id("1.1")).is_some());
        assert_eq!(p.visible_tasks().len(), 2);
        assert_eq!(p.counts(), (0, 0));
    }

    #[test]
    fn parent_pct_rounds() {
        let mk = |done: usize| {
            let mut l = vec![r#"NEW_TASK 1 "a""#.to_string()];
            for n in 1..=3 {
                l.push(format!(r#"NEW_SUBTASK 1.{n} "s""#));
            }
            for n in 1..=done {
                l.push(format!("SUBTASK_DONE 1.{n}"));
            }
            let refs: Vec<&str> = l.iter().map(String::as_str).collect();
            let text: Vec<String> = refs
                .iter()
                .enumerate()
                .map(|(i, x)| format!("2026-12-10T15:00:{i:02}+01:00 {x}"))
                .collect();
            board(&text.join("\n"))
        };
        assert_eq!(mk(1).current().pct(id("1")), Some(33));
        assert_eq!(mk(2).current().pct(id("1")), Some(67));
    }

    #[test]
    fn parent_pct_ignores_cancelled_and_deleted_subtasks() {
        let b = board(&log!(
            r#"NEW_TASK 1 "a""#,
            r#"NEW_SUBTASK 1.1 "b""#,
            r#"NEW_SUBTASK 1.2 "c""#,
            r#"NEW_SUBTASK 1.3 "d""#,
            r#"NEW_SUBTASK 1.4 "e""#,
            "SUBTASK_DONE 1.1",
            r#"SUBTASK_CANCELLED 1.2 "no""#,
            "DELETE_SUBTASK 1.3",
        ));
        let p = b.current();
        assert_eq!(p.pct(id("1")), Some(50));
        assert_eq!(p.counts(), (1, 2));
        assert_eq!(p.pct(id("1.4")), None);
    }

    fn sample_events() -> Vec<Event> {
        let mut v = vec![
            Event::Clean { reason: None },
            Event::Clean {
                reason: Some("fresh \"start\"".into()),
            },
            Event::Ask {
                q: QId(3),
                task: None,
                text: "zstd or lz4?".into(),
            },
            Event::Ask {
                q: QId(3),
                task: Some(TaskId::sub(9, 2)),
                text: "q".into(),
            },
            Event::Answer {
                q: QId(3),
                summary: "zstd".into(),
            },
            Event::Retire {
                q: QId(3),
                why: "moot".into(),
            },
            Event::Recalled {
                q: QId(3),
                reply: None,
            },
            Event::Delivered { q: QId(3) },
            Event::Decide {
                d: DId(2),
                q: None,
                task: None,
                text: "x".into(),
            },
            Event::Decide {
                d: DId(2),
                q: Some(QId(3)),
                task: None,
                text: "x".into(),
            },
            Event::Decide {
                d: DId(2),
                q: None,
                task: Some(TaskId::top(1)),
                text: "x".into(),
            },
            Event::Decide {
                d: DId(2),
                q: Some(QId(3)),
                task: Some(TaskId::sub(9, 2)),
                text: "x".into(),
            },
            Event::Session {
                agent: "claude".into(),
                id: "8d3c41b2".into(),
                folder: None,
            },
            Event::Session {
                agent: "claude".into(),
                id: "8d3c41b2".into(),
                folder: Some("/a b/c".into()),
            },
            Event::DetailOn { reason: None },
            Event::DetailOn {
                reason: Some("handoff \"ready\"".into()),
            },
            Event::DetailOff { reason: None },
            Event::DetailOff {
                reason: Some("too noisy".into()),
            },
        ];
        for id in [TaskId::top(9), TaskId::sub(9, 1)] {
            v.extend([
                Event::Described {
                    id,
                    text: "Goal:\nline two \"q\"\n\ttabbed \\ end".into(),
                },
                Event::Context {
                    id,
                    text: "changed x\n\nwhy y".into(),
                },
                Event::NewTask {
                    id,
                    title: "t \"q\"".into(),
                },
                Event::Rename {
                    id,
                    title: "t2".into(),
                },
                Event::Start { id },
                Event::Expect { id, secs: 900 },
                Event::Progress {
                    id,
                    pct: 40,
                    msg: "m".into(),
                    slow: None,
                },
                Event::Progress {
                    id,
                    pct: 40,
                    msg: "m".into(),
                    slow: Some("s".into()),
                },
                Event::Stall {
                    id,
                    on: Stall::Question(QId(3)),
                },
                Event::Stall {
                    id,
                    on: Stall::Text("why".into()),
                },
                Event::Resume { id, msg: None },
                Event::Resume {
                    id,
                    msg: Some("back".into()),
                },
                Event::Done { id, msg: None },
                Event::Done {
                    id,
                    msg: Some("ok".into()),
                },
                Event::Fail {
                    id,
                    reason: "r".into(),
                },
                Event::Cancel {
                    id,
                    reason: "r".into(),
                },
                Event::Delete { id, reason: None },
                Event::Delete {
                    id,
                    reason: Some("oops".into()),
                },
                Event::Committed {
                    id,
                    sha: "a1b2c3d".into(),
                },
                Event::NoCommit { id, reason: None },
                Event::NoCommit {
                    id,
                    reason: Some("r".into()),
                },
                Event::Pushed {
                    id,
                    target: "origin/main".into(),
                },
                Event::Pr {
                    id,
                    pr: "41".into(),
                },
            ]);
        }
        v
    }

    fn entry(line: &str) -> crate::format::Entry {
        match parse_line(line) {
            LogLine::Entry(e) => e,
            other => panic!("not an entry: {other:?}"),
        }
    }

    #[test]
    fn needs_commit_rules() {
        let b = board(&log![
            r#"NEW_TASK 1 "a""#,
            "TASK_DONE 1",
            r#"NEW_TASK 2 "b""#,
            "TASK_DONE 2",
            r#"TASK_NO_COMMIT 2 "research""#,
            r#"NEW_TASK 3 "c""#,
            "TASK_DONE 3",
            "TASK_COMMITTED 3 abc1234",
            r#"NEW_TASK 4 "p""#,
            r#"NEW_SUBTASK 4.1 "s""#,
            "TASK_DONE 4",
        ]);
        let p = b.current();
        assert!(p.needs_commit(p.task(id("1")).unwrap()));
        assert!(!p.needs_commit(p.task(id("2")).unwrap()));
        assert!(!p.needs_commit(p.task(id("3")).unwrap()));
        assert!(!p.needs_commit(p.task(id("4")).unwrap()));
    }

    #[test]
    fn no_commit_lines_parse() {
        for (l, name) in [
            (r#"TASK_NO_COMMIT 7 "r""#, "TASK_NO_COMMIT"),
            ("TASK_NO_COMMIT 7", "TASK_NO_COMMIT"),
            (r#"SUBTASK_NO_COMMIT 9.1 "r""#, "SUBTASK_NO_COMMIT"),
        ] {
            let ev = Event::from_entry(&entry(&format!("2026-12-10T15:00:00+01:00 {l}"))).unwrap();
            assert_eq!(ev.name(), name);
            let line = render_entry("", ev.name(), &ev.args());
            assert_eq!(line.trim_start(), l);
        }
    }

    #[test]
    fn event_round_trip_and_spelling() {
        for ev in sample_events() {
            let line = render_entry("2026-12-10T15:00:00+01:00", ev.name(), &ev.args());
            assert_eq!(Event::from_entry(&entry(&line)), Some(ev.clone()), "{line}");
        }
        assert_eq!(
            Event::Done {
                id: TaskId::sub(9, 1),
                msg: None
            }
            .name(),
            "SUBTASK_DONE"
        );
        assert_eq!(
            Event::NewTask {
                id: TaskId::sub(9, 1),
                title: "t".into()
            }
            .name(),
            "NEW_SUBTASK"
        );
        assert_eq!(
            Event::Rename {
                id: TaskId::top(9),
                title: "t".into()
            }
            .name(),
            "UPDATE_TASK"
        );
        let e = entry(r#"2026-12-10T15:00:00+01:00 TASK_PROGRESS 9 150% "m""#);
        assert!(matches!(
            Event::from_entry(&e),
            Some(Event::Progress { pct: 100, .. })
        ));
        // wire format matches spec 5.7
        let ev = Event::Progress {
            id: TaskId::sub(9, 1),
            pct: 40,
            msg: "Format drafted".into(),
            slow: Some("cargo build slow".into()),
        };
        assert_eq!(
            render_entry("T", ev.name(), &ev.args()),
            r#"T SUBTASK_PROGRESS 9.1 40% "Format drafted" "cargo build slow""#
        );
        // every spelling the code emits is listed
        for ev in sample_events() {
            assert!(
                crate::event::EVENT_NAMES.contains(&ev.name()),
                "{}",
                ev.name()
            );
        }
    }

    #[test]
    fn detail_events_round_trip_multiline() {
        for ev in sample_events().into_iter().filter(|e| {
            matches!(
                e,
                Event::Described { .. }
                    | Event::Context { .. }
                    | Event::DetailOn { .. }
                    | Event::DetailOff { .. }
            )
        }) {
            let line = render_entry("2026-12-10T15:00:00+01:00", ev.name(), &ev.args());
            assert_eq!(line.lines().count(), 1, "{line}");
            let LogLine::Entry(e) = parse_line(&line) else {
                panic!("{line}")
            };
            assert_eq!(Event::from_entry(&e), Some(ev));
        }
    }

    #[test]
    fn description_latest_wins_context_accumulates_detail_survives_clean() {
        let b = board(&log!(
            r#"NEW_TASK 1 "a""#,
            r#"NEW_SUBTASK 1.1 "b""#,
            "DETAIL_ON",
            r#"TASK_DESCRIBED 1 "first""#,
            r#"TASK_DESCRIBED 1 "second\nline""#,
            r#"TASK_CONTEXT 1 "c1""#,
            r#"SUBTASK_CONTEXT 1.1 "s1""#,
            r#"TASK_CONTEXT 1 "c2""#,
            r#"TASK_DESCRIBED 7 "nobody""#,
        ));
        assert!(b.detail);
        let t = b.current().task(id("1")).unwrap();
        assert_eq!(t.description.as_deref(), Some("second\nline"));
        let texts: Vec<&str> = t.context.iter().map(|(_, s)| s.as_str()).collect();
        assert_eq!(texts, ["c1", "c2"]);
        assert_eq!(b.current().task(id("1.1")).unwrap().context.len(), 1);
        let b = board(&log!(
            r#"NEW_TASK 1 "a""#,
            "DETAIL_ON",
            "CLEAN_TASKS",
            r#"NEW_TASK 1 "b""#,
        ));
        assert!(b.detail);
        assert_eq!(b.plans.len(), 2);
        let b = board(&log!("DETAIL_ON", "DETAIL_OFF"));
        assert!(!b.detail);
    }

    #[test]
    fn recall_pending_follows_the_events() {
        let open = r#"OPEN_QUESTION Q3 "zstd?""#;
        let pend = |t: &str| {
            let b = board(t);
            let p = b.current();
            (
                p.questions[&QId(3)].recall_pending,
                p.pending_recalls().len(),
            )
        };
        assert_eq!(pend(&log![open]), (false, 0));
        assert_eq!(pend(&log![open, "QUESTION_RECALLED Q3"]), (true, 1));
        assert_eq!(
            pend(&log![open, "QUESTION_RECALLED Q3", "QUESTION_DELIVERED Q3"]),
            (false, 0)
        );
        assert_eq!(
            pend(&log![
                open,
                "QUESTION_RECALLED Q3",
                "QUESTION_RECALLED Q3",
                "QUESTION_DELIVERED Q3"
            ]),
            (false, 0)
        );
        assert_eq!(
            pend(&log![
                open,
                "QUESTION_RECALLED Q3",
                r#"QUESTION_ANSWERED Q3 "x""#
            ]),
            (false, 0)
        );
        assert_eq!(
            pend(&log![
                open,
                "QUESTION_RECALLED Q3",
                r#"QUESTION_RETIRED Q3 "x""#
            ]),
            (false, 0)
        );
    }

    #[test]
    fn wrong_shapes_are_not_events() {
        for l in [
            "NEW_TASK 9",
            r#"NEW_TASK x "t""#,
            "TASK_DONE",
            r#"TASK_DONE 9 extra"#,
            r#"TASK_PROGRESS 9 40 "m""#,
            r#"TASK_STALLED 9"#,
            r#"TASK_COMMITTED 9 "sha""#,
            r#"OPEN_QUESTION 3 "q""#,
            "TASK_EXPECT 1 0",
            "TASK_EXPECT 1 -5",
            "FOO 1",
        ] {
            let e = entry(&format!("2026-12-10T15:00:00+01:00 {l}"));
            assert_eq!(Event::from_entry(&e), None, "{l}");
        }
    }

    #[test]
    fn duration_parse_format_and_expect_replay() {
        use crate::event::{format_duration, parse_duration_secs};

        assert_eq!(parse_duration_secs("45s"), Some(45));
        assert_eq!(parse_duration_secs("15m"), Some(900));
        assert_eq!(parse_duration_secs("1h30m"), Some(5400));
        assert_eq!(parse_duration_secs("2d"), Some(172_800));
        assert_eq!(parse_duration_secs("0s"), None);
        assert_eq!(parse_duration_secs("15"), None);
        assert_eq!(parse_duration_secs("8d"), None);
        assert_eq!(format_duration(45), "45s");
        assert_eq!(format_duration(900), "15m");
        assert_eq!(format_duration(5400), "1h 30m");
        assert_eq!(format_duration(86_400), "1d");

        let b = board(&log!(
            r#"NEW_TASK 1 "Long run""#,
            "TASK_STARTED 1",
            "TASK_EXPECT 1 900s",
            "TASK_STALLED 1 \"waiting\"",
            "TASK_RESUMED 1",
        ));
        let t = b.current().task(id("1")).unwrap();
        assert_eq!(t.expect_secs, Some(900));
        assert!(t.active_since.is_some());
    }

    #[test]
    fn multi_agent_roster_master_claims_locks_and_directed_messages() {
        let b = board(&log!(
            r#"AGENT_JOIN agy-squirrel antigravity sky push s1 "/tmp/p""#,
            r#"AGENT_JOIN codex-otter codex emerald pull s2 "/tmp/p""#,
            r#"NEW_TASK 1 "Build core""#,
            r#"NEW_SUBTASK 1.1 "Events""#,
            r#"SUBTASK_OFFER 1.1 agy-squirrel codex-otter "please implement""#,
            r#"SUBTASK_CLAIM 1.1 codex-otter"#,
            r#"RESOURCE_LOCK cargo-build codex-otter "running tests""#,
            r#"MESSAGE M1 "General note for master" "phone""#,
            r#"MESSAGE M2 @codex-otter 1.1 "How is it going?" "phone""#,
            r#"MESSAGE M3 from:@agy-squirrel @codex-otter 1.1 "Check edge cases""#,
            r#"MESSAGE_DELIVERED M2 @codex-otter"#,
            r#"MESSAGE_REPLY M2 @codex-otter "Almost done""#,
        ));

        assert!(b.is_multi_agent());
        assert_eq!(b.master.as_deref(), Some("agy-squirrel"));
        assert_eq!(b.agents["agy-squirrel"].color, "sky");
        assert_eq!(b.agents["agy-squirrel"].mode, DeliveryMode::Push);
        assert_eq!(b.agents["codex-otter"].mode, DeliveryMode::Pull);

        // Task 1.1 was offered then claimed (claim clears offered_to).
        let t = b.current().task(id("1.1")).unwrap();
        assert_eq!(t.owner.as_deref(), Some("codex-otter"));
        assert!(t.offered_to.is_none());

        // Lock held by codex-otter.
        assert_eq!(b.locks["cargo-build"].owner, "codex-otter");

        // Routing: M1 (unaddressed) -> master only; M3 (@codex-otter) -> codex-otter only; M2 already delivered.
        let master_pending: Vec<_> = b
            .pending_messages_for("agy-squirrel")
            .iter()
            .map(|m| m.m)
            .collect();
        let codex_pending: Vec<_> = b
            .pending_messages_for("codex-otter")
            .iter()
            .map(|m| m.m)
            .collect();
        assert_eq!(master_pending, vec![MId(1)]);
        assert_eq!(codex_pending, vec![MId(3)]);

        // Agent-to-agent message carries both `by` and `to`.
        let m3 = &b.messages[&MId(3)];
        assert_eq!(m3.by.as_deref(), Some("agy-squirrel"));
        assert_eq!(m3.to.as_deref(), Some("codex-otter"));

        // Reply carries replying agent handle.
        let m2 = &b.messages[&MId(2)];
        assert!(m2.delivered);
        assert_eq!(m2.delivered_by.as_deref(), Some("codex-otter"));
        assert_eq!(m2.replies[0].by.as_deref(), Some("codex-otter"));
        assert_eq!(m2.replies[0].text, "Almost done");

        // Master transfer + leaving releases claims, locks, and master bit.
        let b2 = board(&log!(
            r#"AGENT_JOIN agy-squirrel antigravity sky push s1 "/tmp/p""#,
            r#"AGENT_JOIN codex-otter codex emerald pull s2 "/tmp/p""#,
            r#"NEW_TASK 1 "Build core""#,
            r#"TASK_CLAIM 1 agy-squirrel"#,
            r#"RESOURCE_LOCK src/tui agy-squirrel"#,
            r#"AGENT_MASTER codex-otter "agy hit quota""#,
            r#"AGENT_LEAVE agy-squirrel "session ended""#,
        ));
        assert_eq!(b2.master.as_deref(), Some("codex-otter"));
        assert_eq!(
            b2.master_note.as_ref().map(|(_, s)| s.as_str()),
            Some("agy hit quota")
        );
        assert!(!b2.agents["agy-squirrel"].active);
        assert!(b2.current().task(id("1")).unwrap().owner.is_none());
        assert!(b2.locks.is_empty());
        assert!(!b2.is_multi_agent());
    }

    #[test]
    fn human_message_and_delivery_do_not_advance_last_at() {
        let b = board(&log!(
            r#"NEW_TASK 1 "Build core""#,
            r#"MESSAGE M1 "hello from viewer" "pixel""#,
            r#"MESSAGE_DELIVERED M1"#,
        ));
        let t0: Ts = "2026-12-10T15:00:00+01:00".parse().unwrap();
        assert_eq!(b.last_at, Some(t0));

        // Agent-to-agent message and agent reply DO count as agent activity.
        let b2 = board(&log!(
            r#"NEW_TASK 1 "Build core""#,
            r#"MESSAGE M1 @codex-otter from:@agy-fox "please review""#,
            r#"MESSAGE_DELIVERED M1 @codex-otter"#,
        ));
        let t1: Ts = "2026-12-10T15:00:01+01:00".parse().unwrap();
        assert_eq!(b2.last_at, Some(t1));
    }
}
