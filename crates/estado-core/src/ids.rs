//! Strongly-typed ULID identifiers and human-readable project-scoped codes.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;
use ulid::Ulid;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid identifier: {0:?}")]
pub struct ParseIdError(pub String);

macro_rules! ulid_id {
    ($name:ident, $prefix:literal) => {
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);

        impl $name {
            pub fn new() -> Self {
                Self(format!("{}_{}", $prefix, Ulid::new()))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl Default for $name {
            fn default() -> Self {
                Self::new()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl From<String> for $name {
            fn from(s: String) -> Self {
                Self(s)
            }
        }

        impl From<&str> for $name {
            fn from(s: &str) -> Self {
                Self(s.to_string())
            }
        }
    };
}

ulid_id!(ProjectId, "prj");
ulid_id!(PrincipalId, "prn");
ulid_id!(MilestoneId, "ms");
ulid_id!(EpicId, "epc");
ulid_id!(TaskId, "tsk");
ulid_id!(CapsuleId, "cap");
ulid_id!(QuestionId, "qst");
ulid_id!(DecisionId, "dec");
ulid_id!(ArtifactId, "art");
ulid_id!(ApprovalId, "apr");
ulid_id!(RoomId, "rm");
ulid_id!(ThreadId, "thr");
ulid_id!(MessageId, "msg");
ulid_id!(EventId, "evt");

fn parse_pos_u32(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok().filter(|&n| n >= 1)
}

/// Human-readable task code: `75` (top-level) or `75.1` (subtask). Strictly 2 levels max.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct TaskCode {
    pub task: u32,
    pub sub: Option<u32>,
}

impl TaskCode {
    pub fn top(task: u32) -> Self {
        Self { task, sub: None }
    }

    pub fn sub(task: u32, sub: u32) -> Self {
        Self {
            task,
            sub: Some(sub),
        }
    }

    pub fn is_sub(self) -> bool {
        self.sub.is_some()
    }

    pub fn parent(self) -> Option<Self> {
        self.sub.map(|_| Self::top(self.task))
    }
}

impl fmt::Display for TaskCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.sub {
            None => write!(f, "{}", self.task),
            Some(s) => write!(f, "{}.{}", self.task, s),
        }
    }
}

impl FromStr for TaskCode {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ParseIdError(s.to_string());
        match s.split_once('.') {
            None => Ok(Self::top(parse_pos_u32(s).ok_or_else(err)?)),
            Some((t, sub)) => Ok(Self::sub(
                parse_pos_u32(t).ok_or_else(err)?,
                parse_pos_u32(sub).ok_or_else(err)?,
            )),
        }
    }
}

/// Milestone code (`MS1`, `MS2`, ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MilestoneCode(pub u32);

impl fmt::Display for MilestoneCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "MS{}", self.0)
    }
}

impl FromStr for MilestoneCode {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let rest = s
            .strip_prefix("MS")
            .or_else(|| s.strip_prefix("ms"))
            .ok_or_else(|| ParseIdError(s.to_string()))?;
        Ok(Self(
            parse_pos_u32(rest).ok_or_else(|| ParseIdError(s.to_string()))?,
        ))
    }
}

/// Epic code (`E1`, `E2`, ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EpicCode(pub u32);

impl fmt::Display for EpicCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "E{}", self.0)
    }
}

impl FromStr for EpicCode {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let rest = s
            .strip_prefix('E')
            .or_else(|| s.strip_prefix('e'))
            .ok_or_else(|| ParseIdError(s.to_string()))?;
        Ok(Self(
            parse_pos_u32(rest).ok_or_else(|| ParseIdError(s.to_string()))?,
        ))
    }
}

/// Question code (`Q1`, `Q2`, ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct QuestionCode(pub u32);

impl fmt::Display for QuestionCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Q{}", self.0)
    }
}

impl FromStr for QuestionCode {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let rest = s
            .strip_prefix('Q')
            .or_else(|| s.strip_prefix('q'))
            .ok_or_else(|| ParseIdError(s.to_string()))?;
        Ok(Self(
            parse_pos_u32(rest).ok_or_else(|| ParseIdError(s.to_string()))?,
        ))
    }
}

/// Decision code (`D1`, `D2`, ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DecisionCode(pub u32);

impl fmt::Display for DecisionCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "D{}", self.0)
    }
}

impl FromStr for DecisionCode {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let rest = s
            .strip_prefix('D')
            .or_else(|| s.strip_prefix('d'))
            .ok_or_else(|| ParseIdError(s.to_string()))?;
        Ok(Self(
            parse_pos_u32(rest).ok_or_else(|| ParseIdError(s.to_string()))?,
        ))
    }
}

/// Artifact code (`A1`, `A2`, ...).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ArtifactCode(pub u32);

impl fmt::Display for ArtifactCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "A{}", self.0)
    }
}

impl FromStr for ArtifactCode {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let rest = s
            .strip_prefix('A')
            .or_else(|| s.strip_prefix('a'))
            .ok_or_else(|| ParseIdError(s.to_string()))?;
        Ok(Self(
            parse_pos_u32(rest).ok_or_else(|| ParseIdError(s.to_string()))?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_code_roundtrip_and_ordering() {
        assert_eq!("75".parse::<TaskCode>().unwrap(), TaskCode::top(75));
        assert_eq!("75.1".parse::<TaskCode>().unwrap(), TaskCode::sub(75, 1));
        assert_eq!(TaskCode::sub(75, 1).to_string(), "75.1");
        assert_eq!(TaskCode::sub(75, 1).parent(), Some(TaskCode::top(75)));
        assert!(TaskCode::top(75) < TaskCode::sub(75, 1));
        for bad in ["", "0", "75.0", "75.1.2", "-1", "Q1", "75."] {
            assert!(bad.parse::<TaskCode>().is_err(), "expected err for {bad}");
        }
    }

    #[test]
    fn entity_codes_parse_case_insensitively() {
        assert_eq!("MS1".parse::<MilestoneCode>().unwrap(), MilestoneCode(1));
        assert_eq!("ms12".parse::<MilestoneCode>().unwrap(), MilestoneCode(12));
        assert_eq!("E3".parse::<EpicCode>().unwrap(), EpicCode(3));
        assert_eq!("e3".parse::<EpicCode>().unwrap(), EpicCode(3));
        assert_eq!("Q58".parse::<QuestionCode>().unwrap(), QuestionCode(58));
        assert_eq!("q58".parse::<QuestionCode>().unwrap(), QuestionCode(58));
        assert_eq!("D4".parse::<DecisionCode>().unwrap(), DecisionCode(4));
        assert_eq!("d4".parse::<DecisionCode>().unwrap(), DecisionCode(4));
        assert_eq!("A12".parse::<ArtifactCode>().unwrap(), ArtifactCode(12));
        assert_eq!("a12".parse::<ArtifactCode>().unwrap(), ArtifactCode(12));
        assert_eq!(ArtifactCode(12).to_string(), "A12");
        assert!("A0".parse::<ArtifactCode>().is_err());
        assert!("MS0".parse::<MilestoneCode>().is_err());
        assert!("E0".parse::<EpicCode>().is_err());
    }

    #[test]
    fn ulid_ids_are_prefixed_and_unique() {
        let a = TaskId::new();
        let b = TaskId::new();
        assert!(a.as_str().starts_with("tsk_"));
        assert_ne!(a, b);
    }
}
