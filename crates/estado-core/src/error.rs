//! Typed storage and domain errors shared across all backends.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("not found: {0}")]
    NotFound(String),

    #[error("already exists: {0}")]
    AlreadyExists(String),

    #[error("optimistic concurrency conflict (expected version {expected}, actual {actual})")]
    VersionConflict { expected: i64, actual: i64 },

    #[error("validation error: {0}")]
    Validation(String),

    #[error("cannot complete parent with unfinished children: {0:?}")]
    UnfinishedChildren(Vec<String>),

    #[error("dependency cycle detected")]
    CycleDetected,

    #[error("unmet dependencies: {0:?}")]
    DependenciesUnmet(Vec<String>),

    #[error("task already claimed by {holder} until {expires_at_ms}")]
    AlreadyClaimed { holder: String, expires_at_ms: i64 },

    #[error("concurrency limit reached ({active}/{max})")]
    ConcurrencyLimitReached { active: u32, max: u32 },

    #[error("lease mismatch or expired")]
    LeaseMismatch,

    #[error("project is paused: {reason}")]
    ProjectPaused { reason: String },

    #[error("storage backend error: {0}")]
    Backend(String),
}

pub type StorageResult<T> = Result<T, StorageError>;
