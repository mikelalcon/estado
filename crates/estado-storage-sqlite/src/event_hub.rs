//! In-process event notification hub + backfill-then-tail `EventStream` with WAL polling fallback.

use estado_core::domain::EventEnvelope;
use estado_core::error::StorageResult;
use estado_core::ids::ProjectId;
use estado_core::storage::{EventStore, EventStreamImpl};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct EventHub {
    subs: Mutex<HashMap<ProjectId, Vec<mpsc::SyncSender<i64>>>>,
}

impl EventHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe(&self, project_id: &ProjectId) -> mpsc::Receiver<i64> {
        let (tx, rx) = mpsc::sync_channel(64);
        let mut map = self.subs.lock().unwrap_or_else(|e| e.into_inner());
        let list = map.entry(project_id.clone()).or_default();
        list.push(tx);
        tracing::debug!(
            project_id = %project_id.0,
            subscribers = list.len(),
            "event hub subscriber registered"
        );
        rx
    }

    pub fn notify(&self, project_id: &ProjectId, seq: i64) {
        let mut map = self.subs.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(list) = map.get_mut(project_id) {
            let mut dropped_full = 0usize;
            let mut disconnected = 0usize;
            list.retain(|tx| match tx.try_send(seq) {
                Ok(()) => true,
                Err(mpsc::TrySendError::Full(_)) => {
                    dropped_full += 1;
                    true
                }
                Err(mpsc::TrySendError::Disconnected(_)) => {
                    disconnected += 1;
                    false
                }
            });
            if dropped_full > 0 || disconnected > 0 {
                tracing::debug!(
                    project_id = %project_id.0,
                    seq,
                    dropped_full,
                    disconnected,
                    "event hub notify delivery skipped lagging or disconnected subscribers"
                );
            }
        }
    }
}

pub struct SqliteEventStream<S> {
    store: Arc<S>,
    project_id: ProjectId,
    cursor_seq: i64,
    rx: mpsc::Receiver<i64>,
    buffer: VecDeque<EventEnvelope>,
}

impl<S: EventStore + 'static> SqliteEventStream<S> {
    pub fn new(
        store: Arc<S>,
        project_id: ProjectId,
        since_seq: i64,
        rx: mpsc::Receiver<i64>,
    ) -> Self {
        Self {
            store,
            project_id,
            cursor_seq: since_seq,
            rx,
            buffer: VecDeque::new(),
        }
    }

    fn refill(&mut self) -> StorageResult<usize> {
        let batch = self
            .store
            .list_events(&self.project_id, self.cursor_seq, 128)?;
        let count = batch.len();
        if let Some(last) = batch.last() {
            self.cursor_seq = last.seq;
        }
        self.buffer.extend(batch);
        Ok(count)
    }
}

impl<S: EventStore + 'static> EventStreamImpl for SqliteEventStream<S> {
    fn recv_timeout(&mut self, timeout: Duration) -> StorageResult<Option<EventEnvelope>> {
        let deadline = Instant::now() + timeout;
        let mut polled_wal = false;
        loop {
            if let Some(ev) = self.buffer.pop_front() {
                return Ok(Some(ev));
            }
            let added = match self.refill() {
                Ok(n) => n,
                Err(err) => {
                    tracing::warn!(
                        project_id = %self.project_id.0,
                        cursor_seq = self.cursor_seq,
                        error = %err,
                        "sqlite event stream refill failed"
                    );
                    return Err(err);
                }
            };
            if added > 0 && polled_wal {
                tracing::debug!(
                    project_id = %self.project_id.0,
                    events = added,
                    cursor_seq = self.cursor_seq,
                    "cross-process WAL wakeup delivered events"
                );
            }
            if let Some(ev) = self.buffer.pop_front() {
                return Ok(Some(ev));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(None);
            }
            // Wait on in-process signal, capping slice at 50ms so cross-process WAL writes wake promptly.
            let slice = remaining.min(Duration::from_millis(50));
            match self.rx.recv_timeout(slice) {
                Ok(_) => {
                    polled_wal = false;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    polled_wal = true;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    tracing::warn!(
                        project_id = %self.project_id.0,
                        cursor_seq = self.cursor_seq,
                        "sqlite event hub channel disconnected"
                    );
                    return Ok(None);
                }
            }
        }
    }
}
