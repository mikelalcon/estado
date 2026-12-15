//! Headless BYOA agent runner daemon, native-wake helpers, Context Capsule session
//! lifecycle manager, official CLI adapters, isolated git worktrees, optional PTY
//! wake bridge, and awaiting-approval hook/PTY detection (Phase 2b / 77.1–77.7).

pub mod adapters;
pub mod capsule;
pub mod daemon;
pub mod error;
pub mod native_wake;
pub mod pty_wrap;
pub mod session;
pub mod tos;
pub mod worktree;

pub use adapters::{
    AdapterCommandSpec, AdapterEvent, AdapterTurnRequest, AdapterTurnResult, AgentAdapter,
    BoxFuture, ClaudePrintAdapter, CodexAppServerAdapter, CodexExecAdapter, MockAdapter,
    MockTurnScript,
};
pub use capsule::{
    DEFAULT_MAX_CAPSULE_CHARS, render_capsule_prompt, render_capsule_prompt_bounded,
};
pub use daemon::{
    ControlSignal, HttpRunnerTransport, InMemoryRunnerTransport, RunnerConfig, RunnerDaemon,
    RunnerStats, RunnerStopReason, RunnerTransport, TelemetryUpdate, WorkAssignment,
};
pub use error::{RunnerError, RunnerResult};
pub use native_wake::{
    ApprovalPromptSignal, ApprovalSource, HookAction, NativeWakeMode, format_compact_inbox_poll,
    generate_hook_snippets, parse_claude_hook_event,
};
pub use pty_wrap::{
    PtyBridgeConfig, PtyPair, PtyQuiescenceDetector, PtyWakeController, PtyWakeEvent,
    PtyWakeMessage, open_pty_pair, strip_ansi_escapes,
};
pub use session::{ActiveSession, SessionAction, SessionKey, SessionManager, SessionRoleKind};
pub use tos::{
    API_KEY_ENV_VARS, CLOUD_BILLING_FLAG_VARS, TosGuardrailConfig, has_api_billing_env,
    validate_tos_compliance, validate_tos_compliance_from_env,
};
pub use worktree::{
    PruneReport, WorktreeHandle, WorktreeInfo, WorktreeManager, branch_name_for_task, is_dirty,
};
