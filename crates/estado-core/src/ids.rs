//! Task, question and decision ids. Handed out by estado, never reused.

use std::fmt;
use std::str::FromStr;

/// A string that is not a valid id of the expected kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseIdError(pub String);

impl fmt::Display for ParseIdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "invalid id: {:?}", self.0)
    }
}

impl std::error::Error for ParseIdError {}

/// Parse a positive decimal number made only of ASCII digits.
fn parse_number(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok().filter(|&n| n >= 1)
}

/// A task id: `9` (top level) or `9.1` (sub-task). Only two levels exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TaskId {
    pub task: u32,
    pub sub: Option<u32>,
}

impl TaskId {
    pub fn top(task: u32) -> Self {
        TaskId { task, sub: None }
    }

    pub fn sub(task: u32, sub: u32) -> Self {
        TaskId {
            task,
            sub: Some(sub),
        }
    }

    pub fn is_sub(&self) -> bool {
        self.sub.is_some()
    }

    pub fn parent(&self) -> Option<TaskId> {
        self.sub.map(|_| TaskId::top(self.task))
    }
}

impl FromStr for TaskId {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ParseIdError(s.to_string());
        match s.split_once('.') {
            None => Ok(TaskId::top(parse_number(s).ok_or_else(err)?)),
            Some((task, sub)) => Ok(TaskId::sub(
                parse_number(task).ok_or_else(err)?,
                parse_number(sub).ok_or_else(err)?,
            )),
        }
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.sub {
            None => write!(f, "{}", self.task),
            Some(sub) => write!(f, "{}.{}", self.task, sub),
        }
    }
}

/// A question id such as `Q3` (`q3` is accepted on input).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct QId(pub u32);

/// A decision id such as `D2` (`d2` is accepted on input).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DId(pub u32);

/// A message id such as `M3` (`m3` is accepted on input).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct MId(pub u32);

impl FromStr for MId {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_prefixed(s, 'M').map(MId)
    }
}

impl fmt::Display for MId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "M{}", self.0)
    }
}

fn parse_prefixed(s: &str, prefix: char) -> Result<u32, ParseIdError> {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.eq_ignore_ascii_case(&prefix) => {
            parse_number(chars.as_str()).ok_or_else(|| ParseIdError(s.to_string()))
        }
        _ => Err(ParseIdError(s.to_string())),
    }
}

impl FromStr for QId {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_prefixed(s, 'Q').map(QId)
    }
}

impl FromStr for DId {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_prefixed(s, 'D').map(DId)
    }
}

impl fmt::Display for QId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Q{}", self.0)
    }
}

impl fmt::Display for DId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "D{}", self.0)
    }
}

/// An entity a message thread can be anchored to: a task (`9`, `9.1`),
/// a question (`Q3`), or a decision (`D2`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EntityId {
    Task(TaskId),
    Question(QId),
    Decision(DId),
}

impl FromStr for EntityId {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if let Ok(q) = s.parse::<QId>() {
            return Ok(EntityId::Question(q));
        }
        if let Ok(d) = s.parse::<DId>() {
            return Ok(EntityId::Decision(d));
        }
        if let Ok(t) = s.parse::<TaskId>() {
            return Ok(EntityId::Task(t));
        }
        Err(ParseIdError(s.to_string()))
    }
}

impl fmt::Display for EntityId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EntityId::Task(t) => write!(f, "{t}"),
            EntityId::Question(q) => write!(f, "{q}"),
            EntityId::Decision(d) => write!(f, "{d}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_ids_parse_and_print() {
        assert_eq!("9".parse::<TaskId>().unwrap(), TaskId::top(9));
        assert_eq!("9.1".parse::<TaskId>().unwrap(), TaskId::sub(9, 1));
        assert_eq!(TaskId::sub(9, 1).to_string(), "9.1");
        for bad in ["", "0", "9.0", "9.1.2", "Q3", "-1", "9.", "x"] {
            assert!(bad.parse::<TaskId>().is_err(), "{bad}");
        }
        assert!(TaskId::top(9) < TaskId::sub(9, 1) && TaskId::sub(9, 2) < TaskId::top(10));
    }

    #[test]
    fn question_and_decision_ids() {
        assert_eq!("Q3".parse::<QId>().unwrap(), QId(3));
        assert_eq!("q3".parse::<QId>().unwrap(), QId(3));
        assert_eq!(QId(3).to_string(), "Q3");
        assert_eq!("D2".parse::<DId>().unwrap(), DId(2));
        assert_eq!(DId(2).to_string(), "D2");
        assert!("Q0".parse::<QId>().is_err());
        assert!("3".parse::<QId>().is_err());
    }

    #[test]
    fn parent_and_is_sub() {
        assert_eq!(TaskId::sub(9, 1).parent(), Some(TaskId::top(9)));
        assert_eq!(TaskId::top(9).parent(), None);
        assert!(TaskId::sub(9, 1).is_sub() && !TaskId::top(9).is_sub());
    }
}
