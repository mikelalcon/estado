//! Typed errors for the Estado v2 bidirectional sync engine.

use thiserror::Error;

#[derive(Debug, Error)]
pub enum SyncError {
    #[error("cryptographic error: {0}")]
    Crypto(String),

    #[error("sync database error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("canonical storage error: {0}")]
    Storage(#[from] estado_core::error::StorageError),

    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("not found: {0}")]
    NotFound(String),

    #[error("validation error: {0}")]
    Validation(String),

    #[error("connector error: {0}")]
    Connector(String),

    #[error("git error: {0}")]
    Git(String),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

pub type SyncResult<T> = Result<T, SyncError>;
