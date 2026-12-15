//! Error types for the Estado v2 runner daemon and adapters.

use thiserror::Error;

/// Unified error type for `estado-runner`.
#[derive(Debug, Error)]
pub enum RunnerError {
    /// Blocked by ToS / billing guardrails (e.g., `shared_pool`, `@bot/*`, or CI mode
    /// without API-key billing env vars or explicit `--ack-api-billing`).
    #[error("ToS guardrail blocked runner: {0}")]
    TosBlocked(String),

    /// CLI adapter launch, protocol, or execution failure.
    #[error("adapter error: {0}")]
    Adapter(String),

    /// Isolated git worktree management error.
    #[error("worktree error: {0}")]
    Worktree(String),

    /// HTTP / SSE / transport error.
    #[error("transport error: {0}")]
    Transport(String),

    /// Lease claim, renewal, or release failure.
    #[error("lease error: {0}")]
    Lease(String),

    /// PTY bridge allocation or IO error.
    #[error("PTY bridge error: {0}")]
    Pty(String),

    /// Project or server Emergency Brake is active (`paused`).
    #[error("runner paused by emergency brake: {0}")]
    Paused(String),

    /// Agent credential or session was revoked.
    #[error("agent credential revoked: {0}")]
    Revoked(String),

    /// Graceful cancellation / shutdown requested.
    #[error("runner cancelled")]
    Cancelled,

    /// Underlying IO error.
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization or parsing error.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Convenience result alias for `estado-runner`.
pub type RunnerResult<T> = Result<T, RunnerError>;
