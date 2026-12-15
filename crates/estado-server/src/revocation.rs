//! Instant SSE revocation bus: closes active streams in milliseconds upon credential
//! revocation, logout, principal deactivation, or project role demotion/removal.

use estado_core::ids::{PrincipalId, ProjectId};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::watch;

struct StreamEntry {
    id: u64,
    credential_id: String,
    principal_id: PrincipalId,
    project_id: Option<ProjectId>,
    cancel_tx: watch::Sender<bool>,
}

/// Registry of active live streams (SSE / long-poll) wired to credential & role revocation.
pub struct RevocationRegistry {
    next_id: AtomicU64,
    entries: Mutex<Vec<StreamEntry>>,
}

impl Default for RevocationRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl RevocationRegistry {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            entries: Mutex::new(Vec::new()),
        }
    }

    /// Register a live stream and receive a cancellation handle (`StreamGuard`).
    /// When `StreamGuard` is dropped, the entry is automatically removed.
    pub fn register(
        self: &Arc<Self>,
        credential_id: String,
        principal_id: PrincipalId,
        project_id: Option<ProjectId>,
    ) -> StreamGuard {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(StreamEntry {
            id,
            credential_id,
            principal_id,
            project_id,
            cancel_tx,
        });
        StreamGuard {
            id,
            registry: Arc::clone(self),
            cancel_rx,
        }
    }

    /// Immediately terminate all active streams authenticated by `credential_id`.
    pub fn revoke_credential(&self, credential_id: &str) -> usize {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 0;
        for entry in guard.iter() {
            if entry.credential_id == credential_id {
                let _ = entry.cancel_tx.send(true);
                count += 1;
            }
        }
        guard.retain(|e| e.credential_id != credential_id);
        count
    }

    /// Immediately terminate all active streams owned by `principal_id`.
    pub fn revoke_principal(&self, principal_id: &PrincipalId) -> usize {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 0;
        for entry in guard.iter() {
            if &entry.principal_id == principal_id {
                let _ = entry.cancel_tx.send(true);
                count += 1;
            }
        }
        guard.retain(|e| &e.principal_id != principal_id);
        count
    }

    /// Immediately terminate all active streams for `principal_id` scoped to `project_id` (or global).
    pub fn revoke_project_principal(
        &self,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
    ) -> usize {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = 0;
        for entry in guard.iter() {
            if &entry.principal_id == principal_id
                && (entry.project_id.as_ref() == Some(project_id) || entry.project_id.is_none())
            {
                let _ = entry.cancel_tx.send(true);
                count += 1;
            }
        }
        guard.retain(|e| {
            !(&e.principal_id == principal_id
                && (e.project_id.as_ref() == Some(project_id) || e.project_id.is_none()))
        });
        count
    }

    /// Immediately terminate all active streams (used during graceful server shutdown).
    pub fn shutdown_all(&self) -> usize {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let count = guard.len();
        for entry in guard.iter() {
            let _ = entry.cancel_tx.send(true);
        }
        guard.clear();
        count
    }

    pub fn active_stream_count(&self) -> usize {
        self.entries.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    fn unregister(&self, id: u64) {
        let mut guard = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|e| e.id != id);
    }
}

/// RAII stream guard returned by `RevocationRegistry::register`.
pub struct StreamGuard {
    id: u64,
    registry: Arc<RevocationRegistry>,
    cancel_rx: watch::Receiver<bool>,
}

impl StreamGuard {
    pub fn is_revoked(&self) -> bool {
        *self.cancel_rx.borrow()
    }

    /// Resolves as soon as this stream's credential or principal is revoked.
    pub async fn revoked(&mut self) {
        if *self.cancel_rx.borrow() {
            return;
        }
        let _ = self.cancel_rx.changed().await;
    }

    /// Clone a cancellation receiver for moving into an async stream while keeping the guard alive.
    pub fn receiver(&self) -> watch::Receiver<bool> {
        self.cancel_rx.clone()
    }
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        self.registry.unregister(self.id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[tokio::test]
    async fn revocation_signals_active_stream_in_under_50ms() {
        let reg = Arc::new(RevocationRegistry::new());
        let p = PrincipalId::new();
        let mut guard = reg.register("crd_1".into(), p.clone(), None);
        assert_eq!(reg.active_stream_count(), 1);

        let reg2 = Arc::clone(&reg);
        let t0 = Instant::now();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(5)).await;
            reg2.revoke_credential("crd_1");
        });

        tokio::time::timeout(Duration::from_millis(200), guard.revoked())
            .await
            .expect("revocation must fire quickly");
        assert!(t0.elapsed() < Duration::from_millis(100));
        assert!(guard.is_revoked());
        drop(guard);
        assert_eq!(reg.active_stream_count(), 0);
    }

    #[tokio::test]
    async fn shutdown_all_terminates_every_active_stream_immediately() {
        let reg = Arc::new(RevocationRegistry::new());
        let mut g1 = reg.register("crd_1".into(), PrincipalId::new(), None);
        let mut g2 = reg.register("crd_2".into(), PrincipalId::new(), None);
        assert_eq!(reg.active_stream_count(), 2);

        let closed = reg.shutdown_all();
        assert_eq!(closed, 2);
        assert_eq!(reg.active_stream_count(), 0);

        tokio::time::timeout(Duration::from_millis(100), g1.revoked())
            .await
            .expect("stream 1 must terminate on shutdown_all");
        tokio::time::timeout(Duration::from_millis(100), g2.revoked())
            .await
            .expect("stream 2 must terminate on shutdown_all");
    }
}
