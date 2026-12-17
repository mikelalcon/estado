//! Optional `estado wrap <tool>` interactive PTY wake bridge (Phase 2b / 77.6 & 77.7).
//!
//! Monitors PTY output to detect:
//! 1. **Idle quiescence** — a safe window to inject a wake prompt without interrupting
//!    in-flight output.
//! 2. **Interactive approval prompts** — matches common Claude/Codex/Agy permission
//!    prompts and emits [`ApprovalPromptSignal`] (`source = ApprovalSource::PtyExact`),
//!    holding back any queued wake prompt until the approval clears.

use crate::error::{RunnerError, RunnerResult};
use crate::native_wake::{
    ApprovalPromptSignal, ApprovalSource, normalize_single_line, truncate_chars,
};
use estado_core::clock;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::Duration;
use tokio::sync::mpsc;

const DEFAULT_MAX_TAIL_BYTES: usize = 4096;

/// Tracks PTY output timing and recent stripped terminal text to detect both
/// idle quiescence and interactive approval prompts.
#[derive(Clone, Debug)]
pub struct PtyQuiescenceDetector {
    pub idle_threshold_ms: u64,
    pub last_output_at_ms: i64,
    pub recent_tail: String,
    max_tail_bytes: usize,
}

impl PtyQuiescenceDetector {
    pub fn new(idle_threshold_ms: u64, now_ms: i64) -> Self {
        Self {
            idle_threshold_ms,
            last_output_at_ms: now_ms,
            recent_tail: String::new(),
            max_tail_bytes: DEFAULT_MAX_TAIL_BYTES,
        }
    }

    /// Observe a raw PTY output chunk at `now_ms`.
    ///
    /// Strips ANSI escape sequences, appends to `recent_tail`, resets the idle timer,
    /// and returns `Some(ApprovalPromptSignal)` (`ApprovalSource::PtyExact`) if the
    /// recent terminal output contains an interactive permission/approval prompt.
    pub fn observe_output(&mut self, chunk: &str, now_ms: i64) -> Option<ApprovalPromptSignal> {
        self.last_output_at_ms = now_ms;
        let clean = strip_ansi_escapes(chunk);
        if !clean.is_empty() {
            self.recent_tail.push_str(&clean);
            if self.recent_tail.len() > self.max_tail_bytes {
                let mut start = self.recent_tail.len() - self.max_tail_bytes;
                while start < self.recent_tail.len() && !self.recent_tail.is_char_boundary(start) {
                    start += 1;
                }
                self.recent_tail.drain(..start);
            }
        }
        self.detect_approval_prompt()
    }

    /// True if at least `idle_threshold_ms` have elapsed since `last_output_at_ms`.
    pub fn is_quiescent(&self, now_ms: i64) -> bool {
        now_ms.saturating_sub(self.last_output_at_ms) >= self.idle_threshold_ms as i64
    }

    /// Milliseconds remaining before the terminal becomes quiescent (0 if already quiescent).
    pub fn ms_until_quiescent(&self, now_ms: i64) -> u64 {
        let elapsed = now_ms.saturating_sub(self.last_output_at_ms).max(0) as u64;
        self.idle_threshold_ms.saturating_sub(elapsed)
    }

    /// Inspect the trailing lines of `recent_tail` for interactive approval prompts.
    pub fn detect_approval_prompt(&self) -> Option<ApprovalPromptSignal> {
        let recent_lines: Vec<&str> = self
            .recent_tail
            .lines()
            .rev()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .take(8)
            .collect();

        for line in &recent_lines {
            if is_approval_prompt_line(line) {
                return Some(ApprovalPromptSignal {
                    summary: truncate_chars(&normalize_single_line(line), 200),
                    source: ApprovalSource::PtyExact,
                });
            }
        }
        None
    }

    /// Clear buffered terminal tail (e.g., after an approval prompt has been resolved).
    pub fn clear_tail(&mut self) {
        self.recent_tail.clear();
    }
}

/// Configuration for `estado wrap <tool>`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyBridgeConfig {
    pub tool: String,
    pub args: Vec<String>,
    pub idle_threshold_ms: u64,
    pub poll_interval_ms: u64,
    pub wake_prefix: String,
}

impl Default for PtyBridgeConfig {
    fn default() -> Self {
        Self {
            tool: "codex".to_string(),
            args: Vec::new(),
            idle_threshold_ms: 1_500,
            poll_interval_ms: 100,
            wake_prefix: "[estado wake] ".to_string(),
        }
    }
}

/// An owned master/slave PTY file-descriptor pair allocated via `libc::openpty`.
#[cfg(unix)]
#[derive(Debug)]
pub struct PtyPair {
    pub master: std::os::fd::OwnedFd,
    pub slave: std::os::fd::OwnedFd,
}

/// Allocate a macOS/Linux PTY pair via `libc::openpty`, setting `FD_CLOEXEC` on both ends.
#[cfg(unix)]
pub fn open_pty_pair() -> RunnerResult<PtyPair> {
    use std::os::fd::{FromRawFd, OwnedFd};

    let mut master_raw: libc::c_int = -1;
    let mut slave_raw: libc::c_int = -1;

    // SAFETY: `openpty` writes two valid file descriptors when returning 0, and accepts
    // null pointers for optional name/termios/winsize arguments.
    let rc = unsafe {
        libc::openpty(
            &mut master_raw,
            &mut slave_raw,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };

    if rc != 0 {
        let err = std::io::Error::last_os_error();
        tracing::warn!(error = %err, "failed to allocate PTY pair");
        return Err(RunnerError::Pty(format!("openpty failed: {err}")));
    }

    // SAFETY: Both descriptors were freshly created by `openpty` and are exclusively owned here.
    let master = unsafe { OwnedFd::from_raw_fd(master_raw) };
    let slave = unsafe { OwnedFd::from_raw_fd(slave_raw) };

    unsafe {
        let _ = libc::fcntl(master_raw, libc::F_SETFD, libc::FD_CLOEXEC);
        let _ = libc::fcntl(slave_raw, libc::F_SETFD, libc::FD_CLOEXEC);
    }

    tracing::debug!("allocated PTY pair");
    Ok(PtyPair { master, slave })
}

#[cfg(not(unix))]
#[derive(Debug)]
pub struct PtyPair;

#[cfg(not(unix))]
pub fn open_pty_pair() -> RunnerResult<PtyPair> {
    Err(RunnerError::Pty(
        "PTY wake bridge is only supported on Unix platforms".into(),
    ))
}

/// Wake prompt queued for injection once the wrapped TUI reaches quiescence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PtyWakeMessage {
    pub text: String,
    pub append_newline: bool,
}

impl PtyWakeMessage {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            append_newline: true,
        }
    }
}

/// Lifecycle events emitted by [`PtyWakeController`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PtyWakeEvent {
    Injected(String),
    ApprovalDetected(ApprovalPromptSignal),
    ApprovalCleared,
}

/// Async wake bridge controller that coordinates PTY output observation, approval-prompt
/// detection, idle quiescence waiting, and safe wake-prompt injection.
pub struct PtyWakeController {
    config: PtyBridgeConfig,
    detector: PtyQuiescenceDetector,
    pending_wakes: VecDeque<PtyWakeMessage>,
    awaiting_approval: Option<ApprovalPromptSignal>,
}

impl PtyWakeController {
    pub fn new(config: PtyBridgeConfig) -> Self {
        let now = clock::now_ms();
        let detector = PtyQuiescenceDetector::new(config.idle_threshold_ms, now);
        Self {
            config,
            detector,
            pending_wakes: VecDeque::new(),
            awaiting_approval: None,
        }
    }

    pub fn detector(&self) -> &PtyQuiescenceDetector {
        &self.detector
    }

    pub fn awaiting_approval(&self) -> Option<&ApprovalPromptSignal> {
        self.awaiting_approval.as_ref()
    }

    /// Run the controller loop until both `output_rx` and `wake_rx` close.
    ///
    /// Formatted wake payloads are written to `pty_input_tx`, and state events
    /// (`Injected`, `ApprovalDetected`, `ApprovalCleared`) are emitted to `event_tx`.
    pub async fn run(
        &mut self,
        mut output_rx: mpsc::Receiver<String>,
        mut wake_rx: mpsc::Receiver<PtyWakeMessage>,
        pty_input_tx: mpsc::Sender<Vec<u8>>,
        event_tx: mpsc::Sender<PtyWakeEvent>,
    ) -> RunnerResult<()> {
        let poll_ms = self.config.poll_interval_ms.max(10);
        let mut tick = tokio::time::interval(Duration::from_millis(poll_ms));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        let mut output_open = true;
        let mut wake_open = true;

        while output_open || wake_open || !self.pending_wakes.is_empty() {
            tokio::select! {
                maybe_chunk = output_rx.recv(), if output_open => {
                    match maybe_chunk {
                        Some(chunk) => {
                            let now = clock::now_ms();
                            let prior = self.awaiting_approval.clone();
                            let detected = self.detector.observe_output(&chunk, now);
                            match (prior, detected) {
                                (None, Some(sig)) => {
                                    tracing::debug!(
                                        tool = %self.config.tool,
                                        source = sig.source.as_str(),
                                        "PTY approval prompt detected"
                                    );
                                    self.awaiting_approval = Some(sig.clone());
                                    let _ = event_tx.send(PtyWakeEvent::ApprovalDetected(sig)).await;
                                }
                                (Some(prev), Some(sig)) if prev.summary != sig.summary => {
                                    tracing::debug!(
                                        tool = %self.config.tool,
                                        source = sig.source.as_str(),
                                        "PTY approval prompt updated"
                                    );
                                    self.awaiting_approval = Some(sig.clone());
                                    let _ = event_tx.send(PtyWakeEvent::ApprovalDetected(sig)).await;
                                }
                                (Some(_), None) => {
                                    tracing::debug!(
                                        tool = %self.config.tool,
                                        "PTY approval prompt cleared"
                                    );
                                    self.awaiting_approval = None;
                                    let _ = event_tx.send(PtyWakeEvent::ApprovalCleared).await;
                                }
                                _ => {}
                            }
                        }
                        None => {
                            output_open = false;
                        }
                    }
                }
                maybe_wake = wake_rx.recv(), if wake_open => {
                    match maybe_wake {
                        Some(msg) => {
                            self.pending_wakes.push_back(msg);
                        }
                        None => {
                            wake_open = false;
                        }
                    }
                }
                _ = tick.tick() => {
                    // Never inject a wake message while an interactive approval prompt is active
                    // or while the wrapped TUI is actively producing output.
                    if self.awaiting_approval.is_some() {
                        if !output_open && !wake_open {
                            break;
                        }
                        continue;
                    }
                    let now = clock::now_ms();
                    if self.detector.is_quiescent(now)
                        && let Some(msg) = self.pending_wakes.pop_front()
                    {
                        let mut formatted = format!(
                            "{}{}",
                            self.config.wake_prefix,
                            normalize_single_line(&msg.text)
                        );
                        if msg.append_newline {
                            formatted.push('\n');
                        }
                        if pty_input_tx
                            .send(formatted.as_bytes().to_vec())
                            .await
                            .is_err()
                        {
                            tracing::warn!(
                                tool = %self.config.tool,
                                "PTY input channel closed while injecting wake message"
                            );
                            return Err(RunnerError::Pty("PTY input channel closed".into()));
                        }
                        tracing::debug!(
                            tool = %self.config.tool,
                            bytes = formatted.len(),
                            pending_wakes = self.pending_wakes.len(),
                            "injected PTY wake message"
                        );
                        self.detector.last_output_at_ms = now;
                        let _ = event_tx.send(PtyWakeEvent::Injected(formatted)).await;
                    }
                }
            }
        }

        Ok(())
    }
}

fn is_approval_prompt_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    const EXACT_PHRASES: &[&str] = &[
        "do you want to proceed",
        "do you want to run",
        "allow once",
        "allow always",
        "allow this",
        "allow command",
        "approve this",
        "approve command",
        "awaiting approval",
        "bypasssandbox",
        "bypass sandbox",
        "permission required",
        "grant permission",
        "[y/n]",
        "(y/n)",
        "[yes/no]",
    ];

    if EXACT_PHRASES.iter().any(|p| lower.contains(p)) {
        return true;
    }

    if (lower.starts_with("allow ") || lower.starts_with("approve "))
        && (lower.ends_with('?') || lower.ends_with(':'))
    {
        return true;
    }

    false
}

/// Strip ANSI CSI (`\x1b[...`) and OSC (`\x1b]...`) escape sequences from PTY output.
pub fn strip_ansi_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    // CSI sequence ends with a final byte in 0x40..=0x7E.
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    // OSC sequence ends with BEL (\x07) or ST (\x1b\\).
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(_) => {
                    chars.next();
                }
                None => {}
            }
        } else if c != '\r' {
            out.push(c);
        }
    }

    out
}
