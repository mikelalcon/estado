//! Task-scoped provider session lifecycle manager (Phase 2b / 77.3).
//!
//! Enforces the zero-context-rot invariant:
//! - Same `entity_id` + same `role_kind` follow-up -> [`SessionAction::Resume`]
//! - New `entity_id` OR switching to a new review gate ([`SessionRoleKind::ReviewGate`])
//!   -> [`SessionAction::StartFresh`] seeded with the entity's Context Capsule.

use crate::capsule::render_capsule_prompt;
use estado_core::clock;
use estado_core::domain::{ContextCapsule, Task};
use estado_core::identity::InboxItem;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Role scope for a provider session so worker, reviewer, and thread sessions never cross-contaminate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionRoleKind {
    TaskWork,
    ReviewGate,
    ThreadReply,
}

/// Composite lookup key for an active provider session.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionKey {
    pub entity_id: String,
    pub role_kind: SessionRoleKind,
}

impl SessionKey {
    pub fn new(entity_id: impl Into<String>, role_kind: SessionRoleKind) -> Self {
        Self {
            entity_id: entity_id.into(),
            role_kind,
        }
    }

    pub fn task_work(entity_id: impl Into<String>) -> Self {
        Self::new(entity_id, SessionRoleKind::TaskWork)
    }

    pub fn review_gate(entity_id: impl Into<String>) -> Self {
        Self::new(entity_id, SessionRoleKind::ReviewGate)
    }

    pub fn thread_reply(entity_id: impl Into<String>) -> Self {
        Self::new(entity_id, SessionRoleKind::ThreadReply)
    }
}

/// Tracked provider session metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveSession {
    pub key: SessionKey,
    pub provider_session_id: String,
    pub turn_count: u32,
    pub started_at_ms: i64,
    pub last_used_at_ms: i64,
}

/// Decision returned by [`SessionManager::plan_turn`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionAction {
    /// Reuse the existing provider session for a follow-up turn on the same entity & role.
    Resume { provider_session_id: String },
    /// Start a clean zero-history session seeded with the entity's Context Capsule prompt.
    StartFresh { prompt: String },
}

/// Manages active provider session IDs keyed by [`SessionKey`].
#[derive(Clone, Debug, Default)]
pub struct SessionManager {
    sessions: HashMap<SessionKey, ActiveSession>,
    last_key: Option<SessionKey>,
}

impl SessionManager {
    pub fn new() -> Self {
        Self::default()
    }

    /// Decide whether to resume an existing provider session or start a fresh session
    /// seeded with the entity's Context Capsule.
    ///
    /// Core invariant:
    /// - Same `entity_id` + same `role_kind` with an active recorded session (and not a fresh
    ///   review gate switch) -> `SessionAction::Resume { provider_session_id }`.
    /// - New `entity_id` OR switching to a [`SessionRoleKind::ReviewGate`] ->
    ///   `SessionAction::StartFresh { prompt }` seeded with [`render_capsule_prompt`].
    pub fn plan_turn(
        &mut self,
        key: &SessionKey,
        task: &Task,
        capsule: Option<&ContextCapsule>,
        inbox_item: Option<&InboxItem>,
        extra_instructions: Option<&str>,
    ) -> SessionAction {
        // Switching into a ReviewGate always starts a clean unbiased session if the
        // previous active key was different (or if no ReviewGate session exists).
        let switching_to_review =
            key.role_kind == SessionRoleKind::ReviewGate && self.last_key.as_ref() != Some(key);
        if switching_to_review {
            self.sessions.remove(key);
        }

        if let Some(active) = self.sessions.get_mut(key) {
            active.turn_count = active.turn_count.saturating_add(1);
            active.last_used_at_ms = clock::now_ms();
            self.last_key = Some(key.clone());
            return SessionAction::Resume {
                provider_session_id: active.provider_session_id.clone(),
            };
        }

        let prompt = render_capsule_prompt(task, capsule, inbox_item, extra_instructions);
        self.last_key = Some(key.clone());
        SessionAction::StartFresh { prompt }
    }

    /// Record or update the provider session ID emitted by an adapter for `key`.
    pub fn record_session(&mut self, key: SessionKey, provider_session_id: impl Into<String>) {
        let sid = provider_session_id.into();
        if sid.trim().is_empty() {
            return;
        }
        let now = clock::now_ms();
        self.last_key = Some(key.clone());
        self.sessions
            .entry(key.clone())
            .and_modify(|existing| {
                existing.provider_session_id = sid.clone();
                existing.last_used_at_ms = now;
            })
            .or_insert_with(|| ActiveSession {
                key,
                provider_session_id: sid,
                turn_count: 1,
                started_at_ms: now,
                last_used_at_ms: now,
            });
    }

    /// Inspect an active session by key.
    pub fn get(&self, key: &SessionKey) -> Option<&ActiveSession> {
        self.sessions.get(key)
    }

    /// Invalidate all tracked sessions (across every role kind) for `entity_id`.
    pub fn invalidate(&mut self, entity_id: &str) -> usize {
        let before = self.sessions.len();
        self.sessions.retain(|k, _| k.entity_id != entity_id);
        if self
            .last_key
            .as_ref()
            .is_some_and(|k| k.entity_id == entity_id)
        {
            self.last_key = None;
        }
        before - self.sessions.len()
    }

    /// Invalidate a single `(entity_id, role_kind)` session.
    pub fn invalidate_key(&mut self, key: &SessionKey) -> bool {
        if self.last_key.as_ref() == Some(key) {
            self.last_key = None;
        }
        self.sessions.remove(key).is_some()
    }

    /// Clear every tracked provider session.
    pub fn clear_all(&mut self) {
        self.sessions.clear();
        self.last_key = None;
    }

    /// Number of currently tracked sessions.
    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    /// True if no sessions are currently tracked.
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }
}
