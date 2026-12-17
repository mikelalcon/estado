//! Read-only parser & idempotent importer for legacy Estado v1 `.estado/log` files.

use crate::domain::{ActorContext, DecisionStatus, QuestionState, TaskSize, TaskStatus};
use crate::error::{StorageError, StorageResult};
use crate::ids::{ProjectId, QuestionId, TaskId};
use crate::storage::{
    AskQuestionInput, CreateDecisionInput, CreateSubtaskInput, CreateTaskInput, Storage,
    TaskFilter, TaskTransition, UpdateTaskPatch,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

/// Lightweight summary returned by folder inspection before importing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct V1LogPreview {
    pub tasks_total: usize,
    pub tasks_open: usize,
    pub subtasks_total: usize,
    pub questions_total: usize,
    pub questions_open: usize,
    pub decisions_total: usize,
}

/// Options controlling what gets imported from a v1 `.estado/log`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct V1ImportOptions {
    #[serde(default = "default_true")]
    pub include_done_tasks: bool,
    #[serde(default = "default_true")]
    pub include_resolved_questions: bool,
    #[serde(default = "default_true")]
    pub include_decisions: bool,
}

fn default_true() -> bool {
    true
}

impl Default for V1ImportOptions {
    fn default() -> Self {
        Self {
            include_done_tasks: true,
            include_resolved_questions: true,
            include_decisions: true,
        }
    }
}

/// Result returned after importing a v1 `.estado/log` into a v2 project.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct V1ImportSummary {
    pub tasks_imported: usize,
    pub subtasks_imported: usize,
    pub questions_imported: usize,
    pub decisions_imported: usize,
    pub skipped_existing: usize,
    pub source_path: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct V1Subtask {
    pub parent_num: u32,
    pub sub_num: u32,
    pub code: String,
    pub title: String,
    pub description: String,
    pub priority: u8,
    pub status: TaskStatus,
    pub pct: u8,
    pub status_msg: Option<String>,
    pub stall_reason: Option<String>,
    pub stall_question_code: Option<String>,
    pub commit_sha: Option<String>,
    pub no_commit: bool,
    pub deleted: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct V1Task {
    pub task_num: u32,
    pub code: String,
    pub title: String,
    pub description: String,
    pub priority: u8,
    pub status: TaskStatus,
    pub pct: u8,
    pub status_msg: Option<String>,
    pub stall_reason: Option<String>,
    pub stall_question_code: Option<String>,
    pub commit_sha: Option<String>,
    pub no_commit: bool,
    pub deleted: bool,
    pub subtasks: Vec<V1Subtask>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct V1Question {
    pub num: u32,
    pub code: String,
    pub task_code: Option<String>,
    pub title: String,
    pub why: String,
    pub options: Vec<String>,
    pub priority: u8,
    pub state: QuestionState,
    pub pick: Option<(String, u8)>,
    pub answer_summary: Option<String>,
    pub retire_reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct V1Decision {
    pub num: u32,
    pub code: String,
    pub question_code: Option<String>,
    pub task_code: Option<String>,
    pub title: String,
    pub body: String,
    pub alternatives: Vec<String>,
}

/// Parsed snapshot of a legacy v1 `.estado/log` file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct V1LogSnapshot {
    pub project_name: Option<String>,
    pub project_about: Option<String>,
    pub tasks: Vec<V1Task>,
    pub questions: Vec<V1Question>,
    pub decisions: Vec<V1Decision>,
}

impl V1LogSnapshot {
    pub fn preview(&self) -> V1LogPreview {
        let mut tasks_open = 0usize;
        let mut subtasks_total = 0usize;
        for t in &self.tasks {
            if !matches!(
                t.status,
                TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::Failed
            ) {
                tasks_open += 1;
            }
            subtasks_total += t.subtasks.len();
        }
        let questions_open = self
            .questions
            .iter()
            .filter(|q| q.state == QuestionState::Open)
            .count();
        V1LogPreview {
            tasks_total: self.tasks.len(),
            tasks_open,
            subtasks_total,
            questions_total: self.questions.len(),
            questions_open,
            decisions_total: self.decisions.len(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Bare(String),
    Quoted(String),
}

impl Token {
    fn as_str(&self) -> &str {
        match self {
            Self::Bare(s) | Self::Quoted(s) => s.as_str(),
        }
    }

    fn is_quoted(&self) -> bool {
        matches!(self, Self::Quoted(_))
    }
}

fn tokenize_v1_line(line: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let bytes = line.as_bytes();
    let mut i = 0usize;
    let len = bytes.len();

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }

        if bytes[i] == b'"' {
            let start = i;
            i += 1;
            let mut escaped = false;
            while i < len {
                let b = bytes[i];
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    i += 1;
                    break;
                }
                i += 1;
            }
            let slice = &line[start..i];
            let decoded = serde_json::from_str::<String>(slice).unwrap_or_else(|_| {
                slice
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(slice)
                    .to_string()
            });
            tokens.push(Token::Quoted(decoded));
        } else {
            let start = i;
            while i < len && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            tokens.push(Token::Bare(line[start..i].to_string()));
        }
    }
    tokens
}

fn parse_priority(raw: &str) -> Option<u8> {
    let s = raw.trim().to_ascii_uppercase();
    let num = s.strip_prefix('P').unwrap_or(&s);
    num.parse::<u8>().ok().map(|p| p.min(3))
}

fn parse_pct(raw: &str) -> Option<u8> {
    let s = raw.trim().trim_end_matches('%');
    s.parse::<u8>().ok().map(|p| p.min(100))
}

fn parse_subtask_code(raw: &str) -> Option<(u32, u32)> {
    let (a, b) = raw.trim().split_once('.')?;
    Some((a.parse().ok()?, b.parse().ok()?))
}

fn parse_prefixed_num(raw: &str, prefix: char) -> Option<u32> {
    let s = raw.trim();
    let first = s.chars().next()?;
    if first.eq_ignore_ascii_case(&prefix) {
        s[first.len_utf8()..].parse::<u32>().ok()
    } else {
        None
    }
}

fn is_question_code(raw: &str) -> bool {
    parse_prefixed_num(raw, 'Q').is_some()
}

fn append_context(existing: &mut String, extra: &str) {
    let extra = extra.trim();
    if extra.is_empty() {
        return;
    }
    if existing.trim().is_empty() {
        *existing = extra.to_string();
    } else if !existing.contains(extra) {
        existing.push_str("\n\n");
        existing.push_str(extra);
    }
}

/// Parse the text contents of a legacy v1 `.estado/log` file into a structured snapshot.
pub fn parse_v1_log(contents: &str) -> V1LogSnapshot {
    let mut project_name: Option<String> = None;
    let mut project_about: Option<String> = None;
    let mut tasks: BTreeMap<u32, V1Task> = BTreeMap::new();
    let mut subtasks: BTreeMap<(u32, u32), V1Subtask> = BTreeMap::new();
    let mut questions: BTreeMap<u32, V1Question> = BTreeMap::new();
    let mut decisions: BTreeMap<u32, V1Decision> = BTreeMap::new();

    for raw_line in contents.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let tokens = tokenize_v1_line(trimmed);
        if tokens.len() < 2 {
            continue;
        }
        let verb = tokens[1].as_str();
        let args = &tokens[2..];

        match verb {
            "PROJECT_NAME" => {
                if let Some(tok) = args.first() {
                    project_name = Some(tok.as_str().to_string());
                }
            }
            "PROJECT_ABOUT" => {
                if let Some(tok) = args.first() {
                    project_about = Some(tok.as_str().to_string());
                }
            }
            "NEW_TASK" => {
                if args.len() >= 2
                    && let Ok(num) = args[0].as_str().parse::<u32>()
                {
                    let title = args[1].as_str().trim().to_string();
                    tasks.entry(num).or_insert_with(|| V1Task {
                        task_num: num,
                        code: num.to_string(),
                        title,
                        description: String::new(),
                        priority: 2,
                        status: TaskStatus::Defined,
                        pct: 0,
                        status_msg: None,
                        stall_reason: None,
                        stall_question_code: None,
                        commit_sha: None,
                        no_commit: false,
                        deleted: false,
                        subtasks: Vec::new(),
                    });
                }
            }
            "UPDATE_TASK" => {
                if args.len() >= 2
                    && let Ok(num) = args[0].as_str().parse::<u32>()
                    && let Some(t) = tasks.get_mut(&num)
                {
                    let title = args[1].as_str().trim();
                    if !title.is_empty() {
                        t.title = title.to_string();
                    }
                }
            }
            "TASK_PRIORITY" => {
                if args.len() >= 2
                    && let Ok(num) = args[0].as_str().parse::<u32>()
                    && let Some(prio) = parse_priority(args[1].as_str())
                    && let Some(t) = tasks.get_mut(&num)
                {
                    t.priority = prio;
                }
            }
            "TASK_DESCRIBED" => {
                if args.len() >= 2
                    && let Ok(num) = args[0].as_str().parse::<u32>()
                    && let Some(t) = tasks.get_mut(&num)
                {
                    t.description = args[1].as_str().trim().to_string();
                }
            }
            "TASK_CONTEXT" => {
                if args.len() >= 2
                    && let Ok(num) = args[0].as_str().parse::<u32>()
                    && let Some(t) = tasks.get_mut(&num)
                {
                    append_context(&mut t.description, args[1].as_str());
                }
            }
            "TASK_STARTED" => {
                if let Some(arg0) = args.first()
                    && let Ok(num) = arg0.as_str().parse::<u32>()
                    && let Some(t) = tasks.get_mut(&num)
                {
                    t.status = TaskStatus::InProgress;
                    t.stall_reason = None;
                    t.stall_question_code = None;
                }
            }
            "TASK_PROGRESS" => {
                if args.len() >= 2
                    && let Ok(num) = args[0].as_str().parse::<u32>()
                    && let Some(t) = tasks.get_mut(&num)
                {
                    if let Some(pct) = parse_pct(args[1].as_str()) {
                        t.pct = pct.min(99);
                    }
                    if let Some(msg) = args.get(2) {
                        t.status_msg = Some(msg.as_str().to_string());
                    }
                    if t.status == TaskStatus::Defined || t.status == TaskStatus::Stalled {
                        t.status = TaskStatus::InProgress;
                    }
                }
            }
            "TASK_STALLED" => {
                if let Some(arg0) = args.first()
                    && let Ok(num) = arg0.as_str().parse::<u32>()
                    && let Some(t) = tasks.get_mut(&num)
                {
                    t.status = TaskStatus::Stalled;
                    if let Some(reason_tok) = args.get(1) {
                        let r = reason_tok.as_str().trim();
                        if !reason_tok.is_quoted() && is_question_code(r) {
                            t.stall_question_code = Some(r.to_ascii_uppercase());
                            t.stall_reason = Some(format!("Waiting on {}", r.to_ascii_uppercase()));
                        } else if !r.is_empty() {
                            t.stall_reason = Some(r.to_string());
                        }
                    }
                }
            }
            "TASK_RESUMED" => {
                if let Some(arg0) = args.first()
                    && let Ok(num) = arg0.as_str().parse::<u32>()
                    && let Some(t) = tasks.get_mut(&num)
                {
                    t.status = TaskStatus::InProgress;
                    t.stall_reason = None;
                    t.stall_question_code = None;
                    if let Some(msg) = args.get(1) {
                        t.status_msg = Some(msg.as_str().to_string());
                    }
                }
            }
            "TASK_DONE" => {
                if let Some(arg0) = args.first()
                    && let Ok(num) = arg0.as_str().parse::<u32>()
                    && let Some(t) = tasks.get_mut(&num)
                {
                    t.status = TaskStatus::Done;
                    t.pct = 100;
                    t.stall_reason = None;
                    t.stall_question_code = None;
                    if let Some(msg) = args.get(1) {
                        t.status_msg = Some(msg.as_str().to_string());
                    }
                }
            }
            "TASK_CANCELLED" | "CANCEL_TASK" => {
                if let Some(arg0) = args.first()
                    && let Ok(num) = arg0.as_str().parse::<u32>()
                    && let Some(t) = tasks.get_mut(&num)
                {
                    t.status = TaskStatus::Cancelled;
                    if let Some(msg) = args.get(1) {
                        t.status_msg = Some(msg.as_str().to_string());
                    }
                }
            }
            "TASK_FAILED" => {
                if let Some(arg0) = args.first()
                    && let Ok(num) = arg0.as_str().parse::<u32>()
                    && let Some(t) = tasks.get_mut(&num)
                {
                    t.status = TaskStatus::Failed;
                    if let Some(msg) = args.get(1) {
                        t.status_msg = Some(msg.as_str().to_string());
                    }
                }
            }
            "TASK_COMMITTED" => {
                if args.len() >= 2
                    && let Ok(num) = args[0].as_str().parse::<u32>()
                    && let Some(t) = tasks.get_mut(&num)
                {
                    t.commit_sha = Some(args[1].as_str().to_string());
                }
            }
            "TASK_NO_COMMIT" => {
                if let Some(arg0) = args.first()
                    && let Ok(num) = arg0.as_str().parse::<u32>()
                    && let Some(t) = tasks.get_mut(&num)
                {
                    t.no_commit = true;
                }
            }
            "DELETE_TASK" => {
                if let Some(arg0) = args.first()
                    && let Ok(num) = arg0.as_str().parse::<u32>()
                    && let Some(t) = tasks.get_mut(&num)
                {
                    t.deleted = true;
                }
            }
            "NEW_SUBTASK" => {
                if args.len() >= 2
                    && let Some((parent, sub)) = parse_subtask_code(args[0].as_str())
                {
                    let title = args[1].as_str().trim().to_string();
                    subtasks.entry((parent, sub)).or_insert_with(|| V1Subtask {
                        parent_num: parent,
                        sub_num: sub,
                        code: format!("{parent}.{sub}"),
                        title,
                        description: String::new(),
                        priority: 2,
                        status: TaskStatus::Defined,
                        pct: 0,
                        status_msg: None,
                        stall_reason: None,
                        stall_question_code: None,
                        commit_sha: None,
                        no_commit: false,
                        deleted: false,
                    });
                }
            }
            "UPDATE_SUBTASK" => {
                if args.len() >= 2
                    && let Some(key) = parse_subtask_code(args[0].as_str())
                    && let Some(st) = subtasks.get_mut(&key)
                {
                    let title = args[1].as_str().trim();
                    if !title.is_empty() {
                        st.title = title.to_string();
                    }
                }
            }
            "SUBTASK_PRIORITY" => {
                if args.len() >= 2
                    && let Some(key) = parse_subtask_code(args[0].as_str())
                    && let Some(prio) = parse_priority(args[1].as_str())
                    && let Some(st) = subtasks.get_mut(&key)
                {
                    st.priority = prio;
                }
            }
            "SUBTASK_DESCRIBED" => {
                if args.len() >= 2
                    && let Some(key) = parse_subtask_code(args[0].as_str())
                    && let Some(st) = subtasks.get_mut(&key)
                {
                    st.description = args[1].as_str().trim().to_string();
                }
            }
            "SUBTASK_CONTEXT" => {
                if args.len() >= 2
                    && let Some(key) = parse_subtask_code(args[0].as_str())
                    && let Some(st) = subtasks.get_mut(&key)
                {
                    append_context(&mut st.description, args[1].as_str());
                }
            }
            "SUBTASK_STARTED" => {
                if let Some(arg0) = args.first()
                    && let Some(key) = parse_subtask_code(arg0.as_str())
                    && let Some(st) = subtasks.get_mut(&key)
                {
                    st.status = TaskStatus::InProgress;
                    st.stall_reason = None;
                    st.stall_question_code = None;
                }
            }
            "SUBTASK_PROGRESS" => {
                if args.len() >= 2
                    && let Some(key) = parse_subtask_code(args[0].as_str())
                    && let Some(st) = subtasks.get_mut(&key)
                {
                    if let Some(pct) = parse_pct(args[1].as_str()) {
                        st.pct = pct.min(99);
                    }
                    if let Some(msg) = args.get(2) {
                        st.status_msg = Some(msg.as_str().to_string());
                    }
                    if st.status == TaskStatus::Defined || st.status == TaskStatus::Stalled {
                        st.status = TaskStatus::InProgress;
                    }
                }
            }
            "SUBTASK_STALLED" => {
                if let Some(arg0) = args.first()
                    && let Some(key) = parse_subtask_code(arg0.as_str())
                    && let Some(st) = subtasks.get_mut(&key)
                {
                    st.status = TaskStatus::Stalled;
                    if let Some(reason_tok) = args.get(1) {
                        let r = reason_tok.as_str().trim();
                        if !reason_tok.is_quoted() && is_question_code(r) {
                            st.stall_question_code = Some(r.to_ascii_uppercase());
                            st.stall_reason =
                                Some(format!("Waiting on {}", r.to_ascii_uppercase()));
                        } else if !r.is_empty() {
                            st.stall_reason = Some(r.to_string());
                        }
                    }
                }
            }
            "SUBTASK_RESUMED" => {
                if let Some(arg0) = args.first()
                    && let Some(key) = parse_subtask_code(arg0.as_str())
                    && let Some(st) = subtasks.get_mut(&key)
                {
                    st.status = TaskStatus::InProgress;
                    st.stall_reason = None;
                    st.stall_question_code = None;
                    if let Some(msg) = args.get(1) {
                        st.status_msg = Some(msg.as_str().to_string());
                    }
                }
            }
            "SUBTASK_DONE" => {
                if let Some(arg0) = args.first()
                    && let Some(key) = parse_subtask_code(arg0.as_str())
                    && let Some(st) = subtasks.get_mut(&key)
                {
                    st.status = TaskStatus::Done;
                    st.pct = 100;
                    st.stall_reason = None;
                    st.stall_question_code = None;
                    if let Some(msg) = args.get(1) {
                        st.status_msg = Some(msg.as_str().to_string());
                    }
                }
            }
            "SUBTASK_CANCELLED" | "CANCEL_SUBTASK" => {
                if let Some(arg0) = args.first()
                    && let Some(key) = parse_subtask_code(arg0.as_str())
                    && let Some(st) = subtasks.get_mut(&key)
                {
                    st.status = TaskStatus::Cancelled;
                    if let Some(msg) = args.get(1) {
                        st.status_msg = Some(msg.as_str().to_string());
                    }
                }
            }
            "SUBTASK_FAILED" => {
                if let Some(arg0) = args.first()
                    && let Some(key) = parse_subtask_code(arg0.as_str())
                    && let Some(st) = subtasks.get_mut(&key)
                {
                    st.status = TaskStatus::Failed;
                    if let Some(msg) = args.get(1) {
                        st.status_msg = Some(msg.as_str().to_string());
                    }
                }
            }
            "SUBTASK_COMMITTED" => {
                if args.len() >= 2
                    && let Some(key) = parse_subtask_code(args[0].as_str())
                    && let Some(st) = subtasks.get_mut(&key)
                {
                    st.commit_sha = Some(args[1].as_str().to_string());
                }
            }
            "SUBTASK_NO_COMMIT" => {
                if let Some(arg0) = args.first()
                    && let Some(key) = parse_subtask_code(arg0.as_str())
                    && let Some(st) = subtasks.get_mut(&key)
                {
                    st.no_commit = true;
                }
            }
            "DELETE_SUBTASK" => {
                if let Some(arg0) = args.first()
                    && let Some(key) = parse_subtask_code(arg0.as_str())
                    && let Some(st) = subtasks.get_mut(&key)
                {
                    st.deleted = true;
                }
            }
            "OPEN_QUESTION" => {
                if args.len() >= 2
                    && let Some(num) = parse_prefixed_num(args[0].as_str(), 'Q')
                {
                    // Either `OPEN_QUESTION Q1 8 "Title"` or `OPEN_QUESTION Q66 "Title"`.
                    let (task_code, title) = if args.len() >= 3 && !args[1].is_quoted() {
                        (
                            Some(args[1].as_str().to_string()),
                            args[2].as_str().trim().to_string(),
                        )
                    } else {
                        (None, args[1].as_str().trim().to_string())
                    };
                    questions.entry(num).or_insert_with(|| V1Question {
                        num,
                        code: format!("Q{num}"),
                        task_code,
                        title,
                        why: String::new(),
                        options: Vec::new(),
                        priority: 2,
                        state: QuestionState::Open,
                        pick: None,
                        answer_summary: None,
                        retire_reason: None,
                    });
                }
            }
            "QUESTION_WHY" => {
                if args.len() >= 2
                    && let Some(num) = parse_prefixed_num(args[0].as_str(), 'Q')
                    && let Some(q) = questions.get_mut(&num)
                {
                    q.why = args[1].as_str().trim().to_string();
                }
            }
            "QUESTION_OPTION" => {
                if args.len() >= 2
                    && let Some(num) = parse_prefixed_num(args[0].as_str(), 'Q')
                    && let Some(q) = questions.get_mut(&num)
                {
                    let opt = args[1].as_str().trim().to_string();
                    if !opt.is_empty() && !q.options.contains(&opt) {
                        q.options.push(opt);
                    }
                }
            }
            "QUESTION_PRIORITY" => {
                if args.len() >= 2
                    && let Some(num) = parse_prefixed_num(args[0].as_str(), 'Q')
                    && let Some(prio) = parse_priority(args[1].as_str())
                    && let Some(q) = questions.get_mut(&num)
                {
                    q.priority = prio;
                }
            }
            "QUESTION_PICK" => {
                if args.len() >= 3
                    && let Some(num) = parse_prefixed_num(args[0].as_str(), 'Q')
                    && let Some(sure) = parse_pct(args[1].as_str())
                    && let Some(q) = questions.get_mut(&num)
                {
                    let pick_text = args[2].as_str().trim().to_string();
                    if !pick_text.is_empty() {
                        q.pick = Some((pick_text, sure));
                    }
                }
            }
            "QUESTION_ANSWERED" => {
                if let Some(arg0) = args.first()
                    && let Some(num) = parse_prefixed_num(arg0.as_str(), 'Q')
                    && let Some(q) = questions.get_mut(&num)
                {
                    q.state = QuestionState::Answered;
                    q.answer_summary = Some(
                        args.get(1)
                            .map(|t| t.as_str().trim().to_string())
                            .unwrap_or_default(),
                    );
                }
            }
            "QUESTION_RETIRED" => {
                if let Some(arg0) = args.first()
                    && let Some(num) = parse_prefixed_num(arg0.as_str(), 'Q')
                    && let Some(q) = questions.get_mut(&num)
                {
                    q.state = QuestionState::Retired;
                    q.retire_reason = Some(
                        args.get(1)
                            .map(|t| t.as_str().trim().to_string())
                            .unwrap_or_default(),
                    );
                }
            }
            "DECISION" => {
                if args.len() >= 2
                    && let Some(num) = parse_prefixed_num(args[0].as_str(), 'D')
                {
                    // Format: `DECISION Dn [Qn] [task] "decision and why"`
                    let mut idx = 1usize;
                    let mut question_code: Option<String> = None;
                    let mut task_code: Option<String> = None;
                    while idx + 1 < args.len() && !args[idx].is_quoted() {
                        let tok = args[idx].as_str().trim();
                        if question_code.is_none() && is_question_code(tok) {
                            question_code = Some(tok.to_ascii_uppercase());
                            idx += 1;
                            continue;
                        }
                        if task_code.is_none()
                            && (tok.parse::<u32>().is_ok() || parse_subtask_code(tok).is_some())
                        {
                            task_code = Some(tok.to_string());
                            idx += 1;
                            continue;
                        }
                        break;
                    }
                    let title = args
                        .get(idx)
                        .map(|t| t.as_str().trim().to_string())
                        .unwrap_or_default();
                    if !title.is_empty() {
                        decisions.entry(num).or_insert_with(|| V1Decision {
                            num,
                            code: format!("D{num}"),
                            question_code,
                            task_code,
                            title,
                            body: String::new(),
                            alternatives: Vec::new(),
                        });
                    }
                }
            }
            "DECISION_BODY" => {
                if args.len() >= 2
                    && let Some(num) = parse_prefixed_num(args[0].as_str(), 'D')
                    && let Some(d) = decisions.get_mut(&num)
                {
                    d.body = args[1].as_str().trim().to_string();
                }
            }
            "DECISION_ALT" => {
                if args.len() >= 2
                    && let Some(num) = parse_prefixed_num(args[0].as_str(), 'D')
                    && let Some(d) = decisions.get_mut(&num)
                {
                    let alt = args[1].as_str().trim().to_string();
                    if !alt.is_empty() && !d.alternatives.contains(&alt) {
                        d.alternatives.push(alt);
                    }
                }
            }
            _ => {}
        }
    }

    // Attach non-deleted subtasks to their parent tasks.
    for ((parent_num, _), st) in subtasks {
        if st.deleted {
            continue;
        }
        if let Some(parent) = tasks.get_mut(&parent_num)
            && !parent.deleted
        {
            parent.subtasks.push(st);
        }
    }

    let final_tasks: Vec<V1Task> = tasks.into_values().filter(|t| !t.deleted).collect();
    let final_questions: Vec<V1Question> = questions.into_values().collect();
    let final_decisions: Vec<V1Decision> = decisions.into_values().collect();

    V1LogSnapshot {
        project_name,
        project_about,
        tasks: final_tasks,
        questions: final_questions,
        decisions: final_decisions,
    }
}

/// Read and parse a legacy v1 `.estado/log` file from disk (strictly read-only).
pub fn inspect_v1_log_file(log_path: &Path) -> std::io::Result<V1LogPreview> {
    let contents = std::fs::read_to_string(log_path)?;
    Ok(parse_v1_log(&contents).preview())
}

fn norm_key(s: &str) -> String {
    s.trim().to_ascii_lowercase()
}

struct PendingTransition<'a> {
    task_id: TaskId,
    status: TaskStatus,
    pct: u8,
    status_msg: Option<&'a str>,
    stall_reason: Option<&'a str>,
    stall_question_code: Option<&'a str>,
    commit_sha: Option<&'a str>,
    no_commit: bool,
}

fn apply_task_final_state(
    store: &dyn Storage,
    actor: &ActorContext,
    tr: &PendingTransition<'_>,
    stall_question_id: Option<QuestionId>,
) -> StorageResult<()> {
    let task_id = &tr.task_id;
    if tr.commit_sha.is_some() || tr.no_commit {
        let cur = store.get_task(task_id)?;
        store.update_task(
            actor,
            task_id,
            UpdateTaskPatch {
                commit_sha: tr.commit_sha.map(|s| Some(s.to_string())),
                no_commit: if tr.no_commit { Some(true) } else { None },
                ..Default::default()
            },
            cur.version,
        )?;
    }

    match tr.status {
        TaskStatus::Defined => {}
        TaskStatus::InProgress => {
            store.transition_task(actor, task_id, TaskTransition::Start, None)?;
            if tr.pct > 0 || tr.status_msg.is_some() {
                store.transition_task(
                    actor,
                    task_id,
                    TaskTransition::Progress {
                        pct: tr.pct.min(99),
                        msg: tr.status_msg.unwrap_or("Imported from v1 log").to_string(),
                    },
                    None,
                )?;
            }
        }
        TaskStatus::InReview => {
            store.transition_task(actor, task_id, TaskTransition::Start, None)?;
            store.transition_task(
                actor,
                task_id,
                TaskTransition::EnterReview {
                    msg: tr.status_msg.map(String::from),
                },
                None,
            )?;
        }
        TaskStatus::Stalled => {
            store.transition_task(actor, task_id, TaskTransition::Start, None)?;
            store.transition_task(
                actor,
                task_id,
                TaskTransition::Stall {
                    reason: tr
                        .stall_reason
                        .or(tr.status_msg)
                        .unwrap_or("Stalled (imported from v1)")
                        .to_string(),
                    question_id: stall_question_id,
                    stall_kind: None,
                },
                None,
            )?;
        }
        TaskStatus::Done => {
            store.complete_task(actor, task_id, tr.status_msg.map(String::from), true)?;
        }
        TaskStatus::Cancelled => {
            store.transition_task(
                actor,
                task_id,
                TaskTransition::Cancel {
                    reason: tr
                        .status_msg
                        .unwrap_or("Cancelled (imported from v1)")
                        .to_string(),
                },
                None,
            )?;
        }
        TaskStatus::Failed => {
            store.transition_task(
                actor,
                task_id,
                TaskTransition::Fail {
                    reason: tr
                        .status_msg
                        .unwrap_or("Failed (imported from v1)")
                        .to_string(),
                },
                None,
            )?;
        }
    }
    Ok(())
}

/// Read a v1 `.estado/log` file and idempotently import its tasks, subtasks, questions,
/// and decisions into `project_id` in `store`. Strictly read-only on `log_path`.
pub fn import_v1_log_into_project(
    store: &dyn Storage,
    actor: &ActorContext,
    project_id: &ProjectId,
    log_path: &Path,
    opts: &V1ImportOptions,
) -> StorageResult<V1ImportSummary> {
    let contents = std::fs::read_to_string(log_path)
        .map_err(|e| StorageError::NotFound(format!("v1 log at {}: {e}", log_path.display())))?;
    let snapshot = parse_v1_log(&contents);

    let mut summary = V1ImportSummary {
        source_path: log_path.display().to_string(),
        ..Default::default()
    };

    // Build idempotency lookups from existing project entities.
    let existing_tasks = store.list_tasks(
        project_id,
        &TaskFilter {
            include_deleted: true,
            ..Default::default()
        },
    )?;

    let mut v1_code_to_task_id: HashMap<String, TaskId> = HashMap::new();
    let mut existing_top_titles: HashMap<String, TaskId> = HashMap::new();
    let mut existing_sub_titles: HashMap<(TaskId, String), TaskId> = HashMap::new();

    for t in &existing_tasks {
        for tag in &t.area_tags {
            if let Some(code) = tag.strip_prefix("v1:") {
                v1_code_to_task_id.insert(code.to_string(), t.id.clone());
            }
        }
        if let Some(ref parent_id) = t.parent_task_id {
            existing_sub_titles.insert((parent_id.clone(), norm_key(&t.title)), t.id.clone());
        } else {
            existing_top_titles.insert(norm_key(&t.title), t.id.clone());
        }
    }

    // Track which questions are actively blocking an open stalled task/subtask.
    let mut blocking_q_codes: HashSet<String> = HashSet::new();
    for t in &snapshot.tasks {
        if t.status == TaskStatus::Stalled
            && let Some(ref qc) = t.stall_question_code
        {
            blocking_q_codes.insert(qc.clone());
        }
        for st in &t.subtasks {
            if st.status == TaskStatus::Stalled
                && let Some(ref qc) = st.stall_question_code
            {
                blocking_q_codes.insert(qc.clone());
            }
        }
    }

    // Pass 1: Create missing tasks & subtasks (leaving final transitions until after questions).
    let mut pending_subtask_transitions: Vec<PendingTransition<'_>> = Vec::new();
    let mut pending_task_transitions: Vec<PendingTransition<'_>> = Vec::new();

    for v1t in &snapshot.tasks {
        if !opts.include_done_tasks
            && matches!(
                v1t.status,
                TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::Failed
            )
        {
            continue;
        }

        let parent_id = if let Some(existing_id) = v1_code_to_task_id
            .get(&v1t.code)
            .or_else(|| existing_top_titles.get(&norm_key(&v1t.title)))
            .cloned()
        {
            summary.skipped_existing += 1;
            v1_code_to_task_id.insert(v1t.code.clone(), existing_id.clone());
            existing_id
        } else {
            let created = store.create_task(
                actor,
                CreateTaskInput {
                    project_id: project_id.clone(),
                    epic_id: None,
                    milestone_id: None,
                    title: v1t.title.clone(),
                    description: v1t.description.clone(),
                    priority: v1t.priority,
                    size: TaskSize::M,
                    area_tags: vec!["v1-import".into(), format!("v1:{}", v1t.code)],
                    assignee_principal_id: None,
                },
            )?;
            summary.tasks_imported += 1;
            v1_code_to_task_id.insert(v1t.code.clone(), created.id.clone());
            existing_top_titles.insert(norm_key(&v1t.title), created.id.clone());
            pending_task_transitions.push(PendingTransition {
                task_id: created.id.clone(),
                status: v1t.status,
                pct: v1t.pct,
                status_msg: v1t.status_msg.as_deref(),
                stall_reason: v1t.stall_reason.as_deref(),
                stall_question_code: v1t.stall_question_code.as_deref(),
                commit_sha: v1t.commit_sha.as_deref(),
                no_commit: v1t.no_commit,
            });
            created.id
        };

        for v1st in &v1t.subtasks {
            if !opts.include_done_tasks
                && matches!(
                    v1st.status,
                    TaskStatus::Done | TaskStatus::Cancelled | TaskStatus::Failed
                )
            {
                continue;
            }
            if let Some(existing_sub) = v1_code_to_task_id
                .get(&v1st.code)
                .or_else(|| existing_sub_titles.get(&(parent_id.clone(), norm_key(&v1st.title))))
                .cloned()
            {
                summary.skipped_existing += 1;
                v1_code_to_task_id.insert(v1st.code.clone(), existing_sub);
            } else {
                let created_sub = store.create_subtask(
                    actor,
                    CreateSubtaskInput {
                        project_id: project_id.clone(),
                        parent_task_id: parent_id.clone(),
                        title: v1st.title.clone(),
                        description: v1st.description.clone(),
                        priority: v1st.priority,
                        size: TaskSize::S,
                        area_tags: vec!["v1-import".into(), format!("v1:{}", v1st.code)],
                        assignee_principal_id: None,
                    },
                )?;
                summary.subtasks_imported += 1;
                v1_code_to_task_id.insert(v1st.code.clone(), created_sub.id.clone());
                existing_sub_titles.insert(
                    (parent_id.clone(), norm_key(&v1st.title)),
                    created_sub.id.clone(),
                );
                pending_subtask_transitions.push(PendingTransition {
                    task_id: created_sub.id,
                    status: v1st.status,
                    pct: v1st.pct,
                    status_msg: v1st.status_msg.as_deref(),
                    stall_reason: v1st.stall_reason.as_deref(),
                    stall_question_code: v1st.stall_question_code.as_deref(),
                    commit_sha: v1st.commit_sha.as_deref(),
                    no_commit: v1st.no_commit,
                });
            }
        }
    }

    // Pass 2: Import questions (linking to created tasks) and map Q# -> QuestionId.
    let existing_questions = store.list_questions(project_id, None)?;
    let mut existing_q_titles: HashMap<String, QuestionId> = existing_questions
        .into_iter()
        .map(|q| (norm_key(&q.title), q.id))
        .collect();
    let mut v1_q_code_to_id: HashMap<String, QuestionId> = HashMap::new();

    for v1q in &snapshot.questions {
        if !opts.include_resolved_questions && v1q.state != QuestionState::Open {
            continue;
        }
        if let Some(existing_qid) = existing_q_titles.get(&norm_key(&v1q.title)).cloned() {
            summary.skipped_existing += 1;
            v1_q_code_to_id.insert(v1q.code.clone(), existing_qid);
            continue;
        }
        let linked_task_id = v1q
            .task_code
            .as_deref()
            .and_then(|c| v1_code_to_task_id.get(c))
            .cloned();
        let blocking = blocking_q_codes.contains(&v1q.code) || v1q.priority <= 1;
        let created_q = store.ask_question(
            actor,
            AskQuestionInput {
                project_id: project_id.clone(),
                task_id: linked_task_id,
                epic_id: None,
                title: v1q.title.clone(),
                why: v1q.why.clone(),
                body: String::new(),
                options: v1q.options.clone(),
                priority: v1q.priority,
                blocking,
                pick: v1q.pick.clone(),
            },
        )?;
        match v1q.state {
            QuestionState::Open => {}
            QuestionState::Answered => {
                let ans = v1q
                    .answer_summary
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Answered in v1 log");
                store.answer_question(actor, &created_q.id, ans.to_string())?;
            }
            QuestionState::Retired => {
                let reason = v1q
                    .retire_reason
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Retired in v1 log");
                store.retire_question(actor, &created_q.id, reason.to_string())?;
            }
        }
        summary.questions_imported += 1;
        v1_q_code_to_id.insert(v1q.code.clone(), created_q.id.clone());
        existing_q_titles.insert(norm_key(&v1q.title), created_q.id);
    }

    // Pass 3: Apply subtask transitions first, then parent task transitions (preserving rollups).
    for tr in &pending_subtask_transitions {
        let qid = tr
            .stall_question_code
            .and_then(|c| v1_q_code_to_id.get(c))
            .cloned();
        apply_task_final_state(store, actor, tr, qid)?;
    }
    for tr in &pending_task_transitions {
        let qid = tr
            .stall_question_code
            .and_then(|c| v1_q_code_to_id.get(c))
            .cloned();
        apply_task_final_state(store, actor, tr, qid)?;
    }

    // Pass 4: Import decisions (and repair any previously broken ref-only titles in place).
    if opts.include_decisions {
        let mut existing_decisions = store.list_decisions(project_id)?;
        let mut existing_d_titles: HashSet<String> = existing_decisions
            .iter()
            .map(|d| norm_key(&d.title))
            .collect();

        for v1d in &snapshot.decisions {
            let linked_q_id = v1d
                .question_code
                .as_deref()
                .and_then(|c| v1_q_code_to_id.get(c))
                .cloned();
            let linked_t_id = v1d
                .task_code
                .as_deref()
                .and_then(|c| v1_code_to_task_id.get(c))
                .cloned();

            if existing_d_titles.contains(&norm_key(&v1d.title)) {
                summary.skipped_existing += 1;
                continue;
            }

            // Repair decisions created by earlier importer builds that stored the
            // leading unquoted task/Q# ref (e.g. "2" or "Q5") as the title.
            let matches_broken_ref = |d: &crate::domain::Decision| {
                let t = d.title.trim();
                v1d.task_code
                    .as_deref()
                    .is_some_and(|c| t.eq_ignore_ascii_case(c))
                    || v1d
                        .question_code
                        .as_deref()
                        .is_some_and(|c| t.eq_ignore_ascii_case(c))
            };
            let broken_idx = existing_decisions
                .iter()
                .position(|d| matches_broken_ref(d) && d.num == v1d.num)
                .or_else(|| existing_decisions.iter().position(matches_broken_ref));
            if let Some(idx) = broken_idx {
                let target_id = existing_decisions[idx].id.clone();
                let repaired = store.update_decision(
                    actor,
                    &target_id,
                    CreateDecisionInput {
                        project_id: project_id.clone(),
                        question_id: linked_q_id,
                        task_id: linked_t_id,
                        epic_id: existing_decisions[idx].epic_id.clone(),
                        title: v1d.title.clone(),
                        body: v1d.body.clone(),
                        alternatives: v1d.alternatives.clone(),
                        status: existing_decisions[idx].status,
                    },
                )?;
                existing_decisions[idx] = repaired;
                summary.decisions_imported += 1;
                existing_d_titles.insert(norm_key(&v1d.title));
                continue;
            }

            store.create_decision(
                actor,
                CreateDecisionInput {
                    project_id: project_id.clone(),
                    question_id: linked_q_id,
                    task_id: linked_t_id,
                    epic_id: None,
                    title: v1d.title.clone(),
                    body: v1d.body.clone(),
                    alternatives: v1d.alternatives.clone(),
                    status: DecisionStatus::Accepted,
                },
            )?;
            summary.decisions_imported += 1;
            existing_d_titles.insert(norm_key(&v1d.title));
        }
    }

    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_V1_LOG: &str = r#"# estado log v1
2026-12-10T16:13:11+01:00 PROJECT_NAME "voxel engine"
2026-12-10T16:13:11+01:00 PROJECT_ABOUT "Fast Rust voxel sandbox"
2026-12-10T16:13:11+01:00 NEW_TASK 1 "Chunk mesher"
2026-12-10T16:13:12+01:00 TASK_PRIORITY 1 P1
2026-12-10T16:13:12+01:00 TASK_DESCRIBED 1 "Greedy meshing with \"quoted\" faces\nand AO"
2026-12-10T16:13:13+01:00 TASK_STARTED 1
2026-12-10T16:13:14+01:00 NEW_SUBTASK 1.1 "Face culling"
2026-12-10T16:13:15+01:00 SUBTASK_DONE 1.1 "Culled hidden faces"
2026-12-10T16:13:16+01:00 SUBTASK_COMMITTED 1.1 abc1234
2026-12-10T16:13:17+01:00 TASK_DONE 1 "Greedy mesher green"
2026-12-10T16:13:18+01:00 TASK_COMMITTED 1 def5678
2026-12-10T16:14:00+01:00 NEW_TASK 2 "Lighting pass"
2026-12-10T16:14:01+01:00 TASK_STARTED 2
2026-12-10T16:14:02+01:00 TASK_PROGRESS 2 60% "Sunlight BFS works"
2026-12-10T16:14:03+01:00 OPEN_QUESTION Q1 2 "Use 4-bit or 8-bit light channels?"
2026-12-10T16:14:03+01:00 QUESTION_WHY Q1 "Memory vs smoothness tradeoff"
2026-12-10T16:14:03+01:00 QUESTION_OPTION Q1 "4-bit RGB+sun"
2026-12-10T16:14:03+01:00 QUESTION_OPTION Q1 "8-bit per channel"
2026-12-10T16:14:03+01:00 QUESTION_PICK Q1 85% "4-bit RGB+sun"
2026-12-10T16:14:03+01:00 QUESTION_PRIORITY Q1 P1
2026-12-10T16:14:04+01:00 TASK_STALLED 2 Q1
2026-12-10T16:15:00+01:00 NEW_TASK 3 "Old abandoned idea"
2026-12-10T16:15:05+01:00 DELETE_TASK 3 "Superseded"
2026-12-10T16:16:00+01:00 OPEN_QUESTION Q2 "Enable wgpu validation?"
2026-12-10T16:16:10+01:00 QUESTION_ANSWERED Q2 "Yes in debug builds"
2026-12-10T16:17:00+01:00 DECISION D1 "Use wgpu for cross-platform rendering"
2026-12-10T16:17:01+01:00 DECISION_BODY D1 "Single backend for Metal and Vulkan"
2026-12-10T16:17:02+01:00 DECISION_ALT D1 "Raw Metal + Vulkan"
"#;

    #[test]
    fn parses_tasks_subtasks_questions_decisions_and_skips_deleted() {
        let snap = parse_v1_log(SAMPLE_V1_LOG);
        assert_eq!(snap.project_name.as_deref(), Some("voxel engine"));
        assert_eq!(
            snap.project_about.as_deref(),
            Some("Fast Rust voxel sandbox")
        );

        // Task 3 was deleted so only 1 & 2 remain.
        assert_eq!(snap.tasks.len(), 2);
        let t1 = &snap.tasks[0];
        assert_eq!(t1.code, "1");
        assert_eq!(t1.priority, 1);
        assert_eq!(t1.status, TaskStatus::Done);
        assert_eq!(t1.pct, 100);
        assert_eq!(t1.commit_sha.as_deref(), Some("def5678"));
        assert!(t1.description.contains("\"quoted\""));
        assert!(t1.description.contains('\n'));
        assert_eq!(t1.subtasks.len(), 1);
        assert_eq!(t1.subtasks[0].code, "1.1");
        assert_eq!(t1.subtasks[0].status, TaskStatus::Done);
        assert_eq!(t1.subtasks[0].commit_sha.as_deref(), Some("abc1234"));

        let t2 = &snap.tasks[1];
        assert_eq!(t2.code, "2");
        assert_eq!(t2.status, TaskStatus::Stalled);
        assert_eq!(t2.stall_question_code.as_deref(), Some("Q1"));
        assert_eq!(t2.pct, 60);

        assert_eq!(snap.questions.len(), 2);
        let q1 = &snap.questions[0];
        assert_eq!(q1.code, "Q1");
        assert_eq!(q1.task_code.as_deref(), Some("2"));
        assert_eq!(q1.state, QuestionState::Open);
        assert_eq!(q1.priority, 1);
        assert_eq!(q1.options.len(), 2);
        assert_eq!(q1.pick, Some(("4-bit RGB+sun".into(), 85)));

        let q2 = &snap.questions[1];
        assert_eq!(q2.state, QuestionState::Answered);
        assert_eq!(q2.answer_summary.as_deref(), Some("Yes in debug builds"));

        assert_eq!(snap.decisions.len(), 1);
        assert_eq!(
            snap.decisions[0].title,
            "Use wgpu for cross-platform rendering"
        );
        assert_eq!(snap.decisions[0].alternatives, vec!["Raw Metal + Vulkan"]);

        let preview = snap.preview();
        assert_eq!(preview.tasks_total, 2);
        assert_eq!(preview.tasks_open, 1);
        assert_eq!(preview.subtasks_total, 1);
        assert_eq!(preview.questions_total, 2);
        assert_eq!(preview.questions_open, 1);
        assert_eq!(preview.decisions_total, 1);
    }

    #[test]
    fn parses_v1_decisions_with_optional_question_and_task_refs() {
        let log = r#"# estado log v1
2026-12-10T10:00:00+00:00 DECISION D1 2 "Hand-written parser for speed"
2026-12-10T10:01:00+00:00 DECISION D2 Q3 9.2 "Compress saves with zstd: 2x faster"
2026-12-10T10:02:00+00:00 DECISION D3 Q5 "Keep cache bounded with LRU"
2026-12-10T10:03:00+00:00 DECISION D4 "Plain decision without refs"
2026-12-10T10:04:00+00:00 DECISION_BODY D2 "Benchmarked on 200MB world"
"#;
        let snap = parse_v1_log(log);
        assert_eq!(snap.decisions.len(), 4);

        assert_eq!(snap.decisions[0].code, "D1");
        assert_eq!(snap.decisions[0].question_code, None);
        assert_eq!(snap.decisions[0].task_code.as_deref(), Some("2"));
        assert_eq!(snap.decisions[0].title, "Hand-written parser for speed");

        assert_eq!(snap.decisions[1].code, "D2");
        assert_eq!(snap.decisions[1].question_code.as_deref(), Some("Q3"));
        assert_eq!(snap.decisions[1].task_code.as_deref(), Some("9.2"));
        assert_eq!(
            snap.decisions[1].title,
            "Compress saves with zstd: 2x faster"
        );
        assert_eq!(snap.decisions[1].body, "Benchmarked on 200MB world");

        assert_eq!(snap.decisions[2].code, "D3");
        assert_eq!(snap.decisions[2].question_code.as_deref(), Some("Q5"));
        assert_eq!(snap.decisions[2].task_code, None);
        assert_eq!(snap.decisions[2].title, "Keep cache bounded with LRU");

        assert_eq!(snap.decisions[3].code, "D4");
        assert_eq!(snap.decisions[3].question_code, None);
        assert_eq!(snap.decisions[3].task_code, None);
        assert_eq!(snap.decisions[3].title, "Plain decision without refs");
    }
}
