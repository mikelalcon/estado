//! ToS and billing guardrails for `estado runner` (Phase 2b / 77.2).
//!
//! Estado NEVER reads, stores, or proxies third-party consumer OAuth tokens.
//! Unattended shared pools (`PoolMode::SharedPool`), shared bots (`@bot/*`),
//! and CI daemon runs require explicit API-key / cloud-billing environment
//! variables or explicit `--ack-api-billing` acknowledgment.

use crate::error::{RunnerError, RunnerResult};
use estado_core::identity::PoolMode;
use serde::{Deserialize, Serialize};

/// Direct LLM API key environment variables that indicate API-billed usage.
pub const API_KEY_ENV_VARS: &[&str] = &[
    "OPENAI_API_KEY",
    "ANTHROPIC_API_KEY",
    "GEMINI_API_KEY",
];

/// Cloud-billing provider flags for official Claude Code cloud backends.
pub const CLOUD_BILLING_FLAG_VARS: &[&str] = &[
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];

/// Configuration checked by [`validate_tos_compliance`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TosGuardrailConfig {
    pub pool_mode: PoolMode,
    pub is_shared_bot: bool,
    pub ci_mode: bool,
    pub ack_api_billing: bool,
}

impl TosGuardrailConfig {
    /// Construct a guardrail config from an agent handle, automatically flagging
    /// `@bot/*` or `bot/*` handles as shared bots.
    pub fn from_handle(
        handle: &str,
        pool_mode: PoolMode,
        ci_mode: bool,
        ack_api_billing: bool,
    ) -> Self {
        let normalized = handle.trim().trim_start_matches('@').to_ascii_lowercase();
        let is_shared_bot = normalized.starts_with("bot/") || normalized == "bot";
        Self {
            pool_mode,
            is_shared_bot,
            ci_mode,
            ack_api_billing,
        }
    }

    /// Returns true if this mode requires API-key / cloud billing or explicit ack.
    pub fn requires_api_billing(&self) -> bool {
        self.pool_mode == PoolMode::SharedPool || self.is_shared_bot || self.ci_mode
    }
}

/// Returns true if any supported API-key or cloud-billing env var is set via `env_lookup`.
///
/// This function deliberately checks only explicit API-key / cloud-billing indicators
/// and NEVER inspects third-party OAuth token files or consumer session caches.
pub fn has_api_billing_env<F>(env_lookup: F) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    for key in API_KEY_ENV_VARS {
        if env_lookup(key).is_some_and(|v| !v.trim().is_empty()) {
            return true;
        }
    }
    for key in CLOUD_BILLING_FLAG_VARS {
        if env_lookup(key).is_some_and(|v| {
            let trimmed = v.trim();
            trimmed == "1" || trimmed.eq_ignore_ascii_case("true")
        }) {
            return true;
        }
    }
    false
}

/// Validate ToS compliance before starting a runner daemon or shared worker.
///
/// Strictly blocks `PoolMode::SharedPool`, shared bots (`@bot/*`), and `ci_mode`
/// unless API-key/cloud billing env vars (`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`,
/// `GEMINI_API_KEY`, or cloud-billing flags) OR `ack_api_billing == true` are present.
pub fn validate_tos_compliance<F>(cfg: &TosGuardrailConfig, env_lookup: F) -> RunnerResult<()>
where
    F: Fn(&str) -> Option<String>,
{
    if !cfg.requires_api_billing() {
        return Ok(());
    }

    if cfg.ack_api_billing || has_api_billing_env(env_lookup) {
        return Ok(());
    }

    let mut reasons = Vec::new();
    if cfg.pool_mode == PoolMode::SharedPool {
        reasons.push("pool_mode=shared_pool");
    }
    if cfg.is_shared_bot {
        reasons.push("shared bot (@bot/*)");
    }
    if cfg.ci_mode {
        reasons.push("ci_mode=true");
    }

    Err(RunnerError::TosBlocked(format!(
        "{} requires API-key or cloud billing (set OPENAI_API_KEY, ANTHROPIC_API_KEY, or GEMINI_API_KEY, or pass --ack-api-billing). Personal consumer subscriptions may only run in manual or owner_pool mode.",
        reasons.join(", ")
    )))
}

/// Convenience wrapper reading environment variables from the current process.
pub fn validate_tos_compliance_from_env(cfg: &TosGuardrailConfig) -> RunnerResult<()> {
    validate_tos_compliance(cfg, |key| std::env::var(key).ok())
}
