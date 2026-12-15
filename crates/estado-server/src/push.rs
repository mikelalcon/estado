//! Push Device Registry, 3-Tier Calm Dispatcher, FCM HTTP v1, APNs HTTP/2 &
//! Privacy-Preserving Local Wake-Ping Relay (Phase 5 / 83.3–83.4).

use crate::error::{ApiError, ApiResult};
use estado_core::clock::now_ms;
use estado_core::identity::InboxTier;
use estado_core::ids::PrincipalId;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use ulid::Ulid;

/// Default active-SSE suppression window (5 seconds): if the user has an active live SSE
/// stream or recent SSE activity within 5s, mobile push is suppressed so their phone never buzzes.
pub const DEFAULT_SSE_SUPPRESSION_WINDOW_MS: i64 = 5_000;

const PUSH_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS push_devices (
    id                TEXT PRIMARY KEY,
    principal_id      TEXT NOT NULL,
    platform          TEXT NOT NULL CHECK (platform IN ('fcm', 'apns', 'relay')),
    device_token      TEXT NOT NULL,
    device_name       TEXT NOT NULL,
    private_push      INTEGER NOT NULL DEFAULT 0 CHECK (private_push IN (0, 1)),
    notify_tiers_json TEXT NOT NULL DEFAULT '["blocking"]',
    quiet_start_hour  INTEGER CHECK (quiet_start_hour IS NULL OR (quiet_start_hour BETWEEN 0 AND 23)),
    quiet_end_hour    INTEGER CHECK (quiet_end_hour IS NULL OR (quiet_end_hour BETWEEN 0 AND 23)),
    relay_url         TEXT,
    active            INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    created_at_ms     INTEGER NOT NULL,
    updated_at_ms     INTEGER NOT NULL,
    UNIQUE (principal_id, platform, device_token)
);
CREATE INDEX IF NOT EXISTS idx_push_devices_principal ON push_devices(principal_id, active);

CREATE TABLE IF NOT EXISTS push_deliveries (
    id            TEXT PRIMARY KEY,
    device_id     TEXT NOT NULL,
    principal_id  TEXT NOT NULL,
    inbox_item_id TEXT NOT NULL,
    status        TEXT NOT NULL CHECK (status IN (
                      'sent',
                      'suppressed_sse',
                      'suppressed_tier',
                      'suppressed_quiet_hours',
                      'failed'
                  )),
    payload_json  TEXT NOT NULL DEFAULT '{}',
    error         TEXT,
    created_at_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_push_deliveries_principal
    ON push_deliveries(principal_id, created_at_ms DESC);
"#;

pub type PushBoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushPlatform {
    Fcm,
    Apns,
    Relay,
}

impl PushPlatform {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fcm => "fcm",
            Self::Apns => "apns",
            Self::Relay => "relay",
        }
    }
}

impl FromStr for PushPlatform {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "fcm" => Ok(Self::Fcm),
            "apns" => Ok(Self::Apns),
            "relay" => Ok(Self::Relay),
            _ => Err(ApiError::BadRequest(format!(
                "invalid push platform {s:?} (expected fcm, apns, or relay)"
            ))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PushDeliveryStatus {
    Sent,
    SuppressedSse,
    SuppressedTier,
    SuppressedQuietHours,
    Failed,
}

impl PushDeliveryStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::SuppressedSse => "suppressed_sse",
            Self::SuppressedTier => "suppressed_tier",
            Self::SuppressedQuietHours => "suppressed_quiet_hours",
            Self::Failed => "failed",
        }
    }
}

impl FromStr for PushDeliveryStatus {
    type Err = ApiError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "sent" => Ok(Self::Sent),
            "suppressed_sse" => Ok(Self::SuppressedSse),
            "suppressed_tier" => Ok(Self::SuppressedTier),
            "suppressed_quiet_hours" => Ok(Self::SuppressedQuietHours),
            "failed" => Ok(Self::Failed),
            _ => Err(ApiError::Internal(format!(
                "invalid push delivery status in db: {s:?}"
            ))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushDevice {
    pub id: String,
    pub principal_id: PrincipalId,
    pub platform: PushPlatform,
    pub device_token: String,
    pub device_name: String,
    pub private_push: bool,
    pub notify_tiers: Vec<InboxTier>,
    pub quiet_start_hour: Option<u8>,
    pub quiet_end_hour: Option<u8>,
    pub relay_url: Option<String>,
    pub active: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RegisterPushDeviceInput {
    pub principal_id: PrincipalId,
    pub platform: PushPlatform,
    pub device_token: String,
    pub device_name: String,
    pub private_push: bool,
    pub notify_tiers: Option<Vec<InboxTier>>,
    pub quiet_start_hour: Option<u8>,
    pub quiet_end_hour: Option<u8>,
    pub relay_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushDeliveryRecord {
    pub id: String,
    pub device_id: String,
    pub principal_id: PrincipalId,
    pub inbox_item_id: String,
    pub status: PushDeliveryStatus,
    pub payload_json: Value,
    pub error: Option<String>,
    pub created_at_ms: i64,
}

// ---------------------------------------------------------------------------
// SQLite WAL PushStore
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct PushStore {
    conn: Arc<Mutex<Connection>>,
}

impl PushStore {
    pub fn open(path: &Path) -> ApiResult<Self> {
        let conn = Connection::open(path)
            .map_err(|e| ApiError::Internal(format!("failed to open push db: {e}")))?;
        configure_and_migrate(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    pub fn open_in_memory() -> ApiResult<Self> {
        let conn = Connection::open_in_memory()
            .map_err(|e| ApiError::Internal(format!("failed to open in-memory push db: {e}")))?;
        configure_and_migrate(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Register or update a push device for `input.principal_id`.
    /// Defaults `notify_tiers` to `[InboxTier::Blocking]` (calm 3-tier policy).
    pub fn register_device(&self, input: RegisterPushDeviceInput) -> ApiResult<PushDevice> {
        let token = input.device_token.trim().to_string();
        if token.is_empty() {
            return Err(ApiError::BadRequest("device_token is required".into()));
        }
        let name = input.device_name.trim().to_string();
        if name.is_empty() {
            return Err(ApiError::BadRequest("device_name is required".into()));
        }
        if let Some(h) = input.quiet_start_hour
            && h > 23
        {
            return Err(ApiError::BadRequest(
                "quiet_start_hour must be between 0 and 23".into(),
            ));
        }
        if let Some(h) = input.quiet_end_hour
            && h > 23
        {
            return Err(ApiError::BadRequest(
                "quiet_end_hour must be between 0 and 23".into(),
            ));
        }

        let tiers = match input.notify_tiers {
            Some(t) if !t.is_empty() => t,
            _ => vec![InboxTier::Blocking],
        };
        let tiers_json = serde_json::to_string(&tiers)
            .map_err(|e| ApiError::Internal(format!("serialize notify_tiers: {e}")))?;
        let now = now_ms();
        let id = format!("psh_{}", Ulid::new());

        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO push_devices
             (id, principal_id, platform, device_token, device_name, private_push,
              notify_tiers_json, quiet_start_hour, quiet_end_hour, relay_url, active,
              created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11, ?12)
             ON CONFLICT(principal_id, platform, device_token) DO UPDATE SET
               device_name       = excluded.device_name,
               private_push      = excluded.private_push,
               notify_tiers_json = excluded.notify_tiers_json,
               quiet_start_hour  = excluded.quiet_start_hour,
               quiet_end_hour    = excluded.quiet_end_hour,
               relay_url         = excluded.relay_url,
               active            = 1,
               updated_at_ms     = excluded.updated_at_ms",
            params![
                &id,
                input.principal_id.as_str(),
                input.platform.as_str(),
                &token,
                &name,
                if input.private_push { 1i64 } else { 0i64 },
                &tiers_json,
                input.quiet_start_hour.map(i64::from),
                input.quiet_end_hour.map(i64::from),
                input.relay_url.as_deref(),
                now,
                now,
            ],
        )
        .map_err(|e| ApiError::Internal(format!("register push device db error: {e}")))?;

        conn.query_row(
            "SELECT id, principal_id, platform, device_token, device_name, private_push,
                    notify_tiers_json, quiet_start_hour, quiet_end_hour, relay_url, active,
                    created_at_ms, updated_at_ms
             FROM push_devices
             WHERE principal_id = ?1 AND platform = ?2 AND device_token = ?3",
            params![input.principal_id.as_str(), input.platform.as_str(), &token],
            row_to_device,
        )
        .map_err(|e| ApiError::Internal(format!("fetch registered push device: {e}")))
    }

    pub fn get_device(&self, device_id: &str) -> ApiResult<Option<PushDevice>> {
        let conn = self.lock_conn();
        conn.query_row(
            "SELECT id, principal_id, platform, device_token, device_name, private_push,
                    notify_tiers_json, quiet_start_hour, quiet_end_hour, relay_url, active,
                    created_at_ms, updated_at_ms
             FROM push_devices WHERE id = ?1",
            params![device_id],
            row_to_device,
        )
        .optional()
        .map_err(|e| ApiError::Internal(format!("get push device: {e}")))
    }

    pub fn list_devices(&self, principal_id: &PrincipalId) -> ApiResult<Vec<PushDevice>> {
        let conn = self.lock_conn();
        let mut stmt = conn
            .prepare(
                "SELECT id, principal_id, platform, device_token, device_name, private_push,
                        notify_tiers_json, quiet_start_hour, quiet_end_hour, relay_url, active,
                        created_at_ms, updated_at_ms
                 FROM push_devices
                 WHERE principal_id = ?1 AND active = 1
                 ORDER BY created_at_ms ASC",
            )
            .map_err(|e| ApiError::Internal(format!("prepare list_devices: {e}")))?;
        let rows = stmt
            .query_map(params![principal_id.as_str()], row_to_device)
            .map_err(|e| ApiError::Internal(format!("query list_devices: {e}")))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| ApiError::Internal(format!("row list_devices: {e}")))?);
        }
        Ok(out)
    }

    /// Delete a push device owned by `caller_principal_id`.
    /// Returns `403 Forbidden` if the device belongs to another principal, or `404 NotFound` if absent.
    pub fn delete_device(
        &self,
        device_id: &str,
        caller_principal_id: &PrincipalId,
    ) -> ApiResult<()> {
        let conn = self.lock_conn();
        let owner: Option<String> = conn
            .query_row(
                "SELECT principal_id FROM push_devices WHERE id = ?1",
                params![device_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| ApiError::Internal(format!("lookup push device owner: {e}")))?;

        let Some(owner_id) = owner else {
            return Err(ApiError::NotFound(format!("push device {device_id}")));
        };
        if owner_id != caller_principal_id.as_str() {
            return Err(ApiError::Forbidden(
                "cannot delete another principal's push device".into(),
            ));
        }
        conn.execute("DELETE FROM push_devices WHERE id = ?1", params![device_id])
            .map_err(|e| ApiError::Internal(format!("delete push device: {e}")))?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_delivery(
        &self,
        device_id: &str,
        principal_id: &PrincipalId,
        inbox_item_id: &str,
        status: PushDeliveryStatus,
        payload_json: Value,
        error: Option<String>,
        created_at_ms: i64,
    ) -> ApiResult<PushDeliveryRecord> {
        let id = format!("pdl_{}", Ulid::new());
        let payload_str = serde_json::to_string(&payload_json)
            .map_err(|e| ApiError::Internal(format!("serialize push payload: {e}")))?;
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO push_deliveries
             (id, device_id, principal_id, inbox_item_id, status, payload_json, error, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                &id,
                device_id,
                principal_id.as_str(),
                inbox_item_id,
                status.as_str(),
                &payload_str,
                error.as_deref(),
                created_at_ms,
            ],
        )
        .map_err(|e| ApiError::Internal(format!("insert push_delivery: {e}")))?;

        Ok(PushDeliveryRecord {
            id,
            device_id: device_id.to_string(),
            principal_id: principal_id.clone(),
            inbox_item_id: inbox_item_id.to_string(),
            status,
            payload_json,
            error,
            created_at_ms,
        })
    }

    pub fn list_deliveries(
        &self,
        principal_id: &PrincipalId,
        limit: usize,
    ) -> ApiResult<Vec<PushDeliveryRecord>> {
        let conn = self.lock_conn();
        let cap = limit.clamp(1, 500) as i64;
        let mut stmt = conn
            .prepare(
                "SELECT id, device_id, principal_id, inbox_item_id, status, payload_json, error, created_at_ms
                 FROM push_deliveries
                 WHERE principal_id = ?1
                 ORDER BY created_at_ms DESC, id DESC
                 LIMIT ?2",
            )
            .map_err(|e| ApiError::Internal(format!("prepare list_deliveries: {e}")))?;
        let rows = stmt
            .query_map(params![principal_id.as_str(), cap], row_to_delivery)
            .map_err(|e| ApiError::Internal(format!("query list_deliveries: {e}")))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r.map_err(|e| ApiError::Internal(format!("row list_deliveries: {e}")))?);
        }
        Ok(out)
    }
}

fn configure_and_migrate(conn: &Connection) -> ApiResult<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(|e| ApiError::Internal(format!("push db pragmas: {e}")))?;
    conn.execute_batch(PUSH_SCHEMA_SQL)
        .map_err(|e| ApiError::Internal(format!("push db schema: {e}")))?;
    Ok(())
}

fn row_to_device(r: &rusqlite::Row<'_>) -> rusqlite::Result<PushDevice> {
    let platform_str: String = r.get(2)?;
    let tiers_str: String = r.get(6)?;
    let platform = PushPlatform::from_str(&platform_str).unwrap_or(PushPlatform::Fcm);
    let notify_tiers: Vec<InboxTier> =
        serde_json::from_str(&tiers_str).unwrap_or_else(|_| vec![InboxTier::Blocking]);
    let quiet_start: Option<i64> = r.get(7)?;
    let quiet_end: Option<i64> = r.get(8)?;
    Ok(PushDevice {
        id: r.get(0)?,
        principal_id: PrincipalId(r.get(1)?),
        platform,
        device_token: r.get(3)?,
        device_name: r.get(4)?,
        private_push: r.get::<_, i64>(5)? != 0,
        notify_tiers,
        quiet_start_hour: quiet_start.map(|h| h as u8),
        quiet_end_hour: quiet_end.map(|h| h as u8),
        relay_url: r.get(9)?,
        active: r.get::<_, i64>(10)? != 0,
        created_at_ms: r.get(11)?,
        updated_at_ms: r.get(12)?,
    })
}

fn row_to_delivery(r: &rusqlite::Row<'_>) -> rusqlite::Result<PushDeliveryRecord> {
    let status_str: String = r.get(4)?;
    let payload_str: String = r.get(5)?;
    let status = PushDeliveryStatus::from_str(&status_str).unwrap_or(PushDeliveryStatus::Failed);
    let payload_json: Value = serde_json::from_str(&payload_str).unwrap_or_else(|_| json!({}));
    Ok(PushDeliveryRecord {
        id: r.get(0)?,
        device_id: r.get(1)?,
        principal_id: PrincipalId(r.get(2)?),
        inbox_item_id: r.get(3)?,
        status,
        payload_json,
        error: r.get(6)?,
        created_at_ms: r.get(7)?,
    })
}

// ---------------------------------------------------------------------------
// Quiet Hours, Active-SSE Suppression & Calm Policy Helpers
// ---------------------------------------------------------------------------

/// Derive the UTC hour (`0..=23`) from Unix epoch milliseconds.
pub fn utc_hour_from_ms(epoch_ms: i64) -> u8 {
    let secs_in_day = epoch_ms.div_euclid(1000).rem_euclid(86_400);
    (secs_in_day / 3600) as u8
}

/// Evaluate whether `hour_utc` (`0..=23`) falls inside `[start_hour, end_hour)`.
/// Cleanly handles midnight wrap-around ranges like `22..7` UTC.
pub fn is_in_quiet_hours(hour_utc: u8, start_hour: Option<u8>, end_hour: Option<u8>) -> bool {
    let (Some(start), Some(end)) = (start_hour, end_hour) else {
        return false;
    };
    if start == end {
        return false;
    }
    if start < end {
        hour_utc >= start && hour_utc < end
    } else {
        hour_utc >= start || hour_utc < end
    }
}

/// Tracks per-principal recent SSE activity timestamps for the 5-second suppression window.
#[derive(Clone, Default)]
pub struct SseActivityTracker {
    last_seen: Arc<Mutex<HashMap<String, i64>>>,
}

impl SseActivityTracker {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record_activity(&self, principal_id: &PrincipalId, at_ms: i64) {
        self.last_seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(principal_id.0.clone(), at_ms);
    }

    pub fn last_activity_ms(&self, principal_id: &PrincipalId) -> Option<i64> {
        self.last_seen
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&principal_id.0)
            .copied()
    }

    pub fn is_recently_active(&self, principal_id: &PrincipalId, current_ms: i64) -> bool {
        self.last_activity_ms(principal_id)
            .is_some_and(|t| current_ms.saturating_sub(t) <= DEFAULT_SSE_SUPPRESSION_WINDOW_MS)
    }
}

/// Evaluation context for calm push dispatch decisions.
#[derive(Clone, Debug)]
pub struct DispatchContext {
    pub now_ms: i64,
    /// Optional explicit UTC hour override (`0..=23`) for deterministic testing.
    pub current_utc_hour: Option<u8>,
    /// True if the principal currently has an active live SSE connection.
    pub has_active_sse: bool,
    /// Optional timestamp of the principal's most recent SSE activity (5s window).
    pub last_sse_activity_ms: Option<i64>,
}

impl DispatchContext {
    pub fn now(has_active_sse: bool) -> Self {
        Self {
            now_ms: now_ms(),
            current_utc_hour: None,
            has_active_sse,
            last_sse_activity_ms: None,
        }
    }

    pub fn effective_utc_hour(&self) -> u8 {
        self.current_utc_hour
            .unwrap_or_else(|| utc_hour_from_ms(self.now_ms))
    }

    pub fn is_sse_suppressed(&self) -> bool {
        self.has_active_sse
            || self.last_sse_activity_ms.is_some_and(|last| {
                self.now_ms.saturating_sub(last) <= DEFAULT_SSE_SUPPRESSION_WINDOW_MS
            })
    }
}

// ---------------------------------------------------------------------------
// Push Payloads & Provider Envelopes (FCM v1, APNs HTTP/2, Private Wake Relay)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushPayload {
    pub title: Option<String>,
    pub body: Option<String>,
    pub project_id: String,
    pub inbox_item_id: String,
    pub tier: InboxTier,
    pub wake_only: bool,
}

impl PushPayload {
    /// Enforce privacy-preserving wake-only stripping whenever `device.private_push` is enabled,
    /// `device.platform == PushPlatform::Relay`, or `self.wake_only` is already true.
    pub fn sanitize_for_device(&self, device: &PushDevice) -> Self {
        if device.private_push || device.platform == PushPlatform::Relay || self.wake_only {
            Self {
                title: None,
                body: None,
                project_id: self.project_id.clone(),
                inbox_item_id: self.inbox_item_id.clone(),
                tier: self.tier,
                wake_only: true,
            }
        } else {
            self.clone()
        }
    }
}

/// Build a canonical FCM HTTP v1 message JSON envelope.
/// When `payload.wake_only` is true, omits `"notification"` completely so Google FCM
/// never sees any title, body, task, or question text.
pub fn build_fcm_v1_message(device_token: &str, payload: &PushPayload) -> Value {
    let mut message = serde_json::Map::new();
    message.insert("token".into(), json!(device_token));

    if !payload.wake_only {
        let mut notif = serde_json::Map::new();
        if let Some(title) = &payload.title {
            notif.insert("title".into(), json!(title));
        }
        if let Some(body) = &payload.body {
            notif.insert("body".into(), json!(body));
        }
        if !notif.is_empty() {
            message.insert("notification".into(), Value::Object(notif));
        }
    }

    message.insert(
        "data".into(),
        json!({
            "wake_only": if payload.wake_only { "true" } else { "false" },
            "project_id": payload.project_id,
            "inbox_item_id": payload.inbox_item_id,
            "tier": payload.tier.as_str(),
        }),
    );
    message.insert("android".into(), json!({ "priority": "HIGH" }));

    json!({ "message": Value::Object(message) })
}

/// Build a canonical APNs HTTP/2 payload JSON envelope.
/// When `payload.wake_only` is true, sends a silent `content-available: 1` wake ping
/// with ZERO `"alert"` or `"sound"` user text.
pub fn build_apns_http2_payload(payload: &PushPayload) -> Value {
    let mut aps = serde_json::Map::new();
    aps.insert("content-available".into(), json!(1));

    if !payload.wake_only {
        let mut alert = serde_json::Map::new();
        if let Some(title) = &payload.title {
            alert.insert("title".into(), json!(title));
        }
        if let Some(body) = &payload.body {
            alert.insert("body".into(), json!(body));
        }
        if !alert.is_empty() {
            aps.insert("alert".into(), Value::Object(alert));
            aps.insert("sound".into(), json!("default"));
        }
    }

    json!({
        "aps": Value::Object(aps),
        "estado": {
            "wake_only": payload.wake_only,
            "project_id": payload.project_id,
            "inbox_item_id": payload.inbox_item_id,
            "tier": payload.tier.as_str(),
        }
    })
}

/// Build a strictly opaque privacy-preserving local wake-ping relay payload.
/// ALWAYS omits title, body, and any user-authored text regardless of input fields.
pub fn build_relay_wake_ping(payload: &PushPayload) -> Value {
    json!({
        "wake_only": true,
        "project_id": payload.project_id,
        "inbox_item_id": payload.inbox_item_id,
        "tier": payload.tier.as_str(),
    })
}

/// Build the provider-specific wire envelope for `device` after applying privacy sanitization.
pub fn build_provider_envelope(device: &PushDevice, payload: &PushPayload) -> Value {
    let sanitized = payload.sanitize_for_device(device);
    match device.platform {
        PushPlatform::Fcm => build_fcm_v1_message(&device.device_token, &sanitized),
        PushPlatform::Apns => build_apns_http2_payload(&sanitized),
        PushPlatform::Relay => build_relay_wake_ping(&sanitized),
    }
}

// ---------------------------------------------------------------------------
// Pluggable Async PushTransport & MockPushTransport
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchedEnvelope {
    pub device_id: String,
    pub platform: PushPlatform,
    pub device_token: String,
    pub relay_url: Option<String>,
    pub envelope: Value,
}

pub trait PushTransport: Send + Sync {
    fn send<'a>(&'a self, envelope: DispatchedEnvelope) -> PushBoxFuture<'a, Result<(), String>>;
}

/// Deterministic in-memory push transport recording every dispatched FCM/APNs/Relay envelope.
#[derive(Clone, Default)]
pub struct MockPushTransport {
    sent: Arc<Mutex<Vec<DispatchedEnvelope>>>,
    fail_error: Arc<Mutex<Option<String>>>,
}

impl MockPushTransport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_failure(&self, err: Option<String>) {
        *self.fail_error.lock().unwrap_or_else(|e| e.into_inner()) = err;
    }

    pub fn sent_envelopes(&self) -> Vec<DispatchedEnvelope> {
        self.sent.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    pub fn clear(&self) {
        self.sent.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
}

impl PushTransport for MockPushTransport {
    fn send<'a>(&'a self, envelope: DispatchedEnvelope) -> PushBoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            if let Some(err) = self
                .fail_error
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone()
            {
                return Err(err);
            }
            self.sent
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(envelope);
            Ok(())
        })
    }
}

// ---------------------------------------------------------------------------
// Calm 3-Tier Mobile Push Dispatcher
// ---------------------------------------------------------------------------

pub struct PushDispatcher<T: PushTransport> {
    store: PushStore,
    transport: T,
}

impl<T: PushTransport> PushDispatcher<T> {
    pub fn new(store: PushStore, transport: T) -> Self {
        Self { store, transport }
    }

    pub fn store(&self) -> &PushStore {
        &self.store
    }

    pub fn transport(&self) -> &T {
        &self.transport
    }

    /// Evaluate calm policy (3-tier check, 5s active-SSE suppression, quiet hours,
    /// `private_push` stripping) and dispatch to all active devices of `principal_id`.
    pub async fn dispatch_for_principal(
        &self,
        principal_id: &PrincipalId,
        payload: &PushPayload,
        ctx: &DispatchContext,
    ) -> ApiResult<Vec<PushDeliveryRecord>> {
        let devices = self.store.list_devices(principal_id)?;
        let hour_utc = ctx.effective_utc_hour();
        let sse_suppressed = ctx.is_sse_suppressed();
        let mut records = Vec::with_capacity(devices.len());

        for device in devices {
            // 1. Calm 3-tier policy check (default: ONLY Blocking dispatches).
            if !device.notify_tiers.contains(&payload.tier) {
                let rec = self.store.record_delivery(
                    &device.id,
                    principal_id,
                    &payload.inbox_item_id,
                    PushDeliveryStatus::SuppressedTier,
                    json!({
                        "tier": payload.tier.as_str(),
                        "allowed_tiers": device.notify_tiers,
                    }),
                    None,
                    ctx.now_ms,
                )?;
                records.push(rec);
                continue;
            }

            // 2. 5s active-SSE suppression check.
            if sse_suppressed {
                let rec = self.store.record_delivery(
                    &device.id,
                    principal_id,
                    &payload.inbox_item_id,
                    PushDeliveryStatus::SuppressedSse,
                    json!({ "reason": "active_sse_stream" }),
                    None,
                    ctx.now_ms,
                )?;
                records.push(rec);
                continue;
            }

            // 3. Per-device quiet hours check (handles midnight wrap e.g. 22..7 UTC).
            if is_in_quiet_hours(hour_utc, device.quiet_start_hour, device.quiet_end_hour) {
                let rec = self.store.record_delivery(
                    &device.id,
                    principal_id,
                    &payload.inbox_item_id,
                    PushDeliveryStatus::SuppressedQuietHours,
                    json!({
                        "hour_utc": hour_utc,
                        "quiet_start_hour": device.quiet_start_hour,
                        "quiet_end_hour": device.quiet_end_hour,
                    }),
                    None,
                    ctx.now_ms,
                )?;
                records.push(rec);
                continue;
            }

            // 4. Privacy-sanitized provider envelope build + transport dispatch.
            let envelope = build_provider_envelope(&device, payload);
            let dispatched = DispatchedEnvelope {
                device_id: device.id.clone(),
                platform: device.platform,
                device_token: device.device_token.clone(),
                relay_url: device.relay_url.clone(),
                envelope: envelope.clone(),
            };
            match self.transport.send(dispatched).await {
                Ok(()) => {
                    let rec = self.store.record_delivery(
                        &device.id,
                        principal_id,
                        &payload.inbox_item_id,
                        PushDeliveryStatus::Sent,
                        envelope,
                        None,
                        ctx.now_ms,
                    )?;
                    records.push(rec);
                }
                Err(err_msg) => {
                    let rec = self.store.record_delivery(
                        &device.id,
                        principal_id,
                        &payload.inbox_item_id,
                        PushDeliveryStatus::Failed,
                        envelope,
                        Some(err_msg),
                        ctx.now_ms,
                    )?;
                    records.push(rec);
                }
            }
        }

        Ok(records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_hours_handles_normal_and_midnight_wrap() {
        assert!(!is_in_quiet_hours(12, None, None));
        assert!(is_in_quiet_hours(2, Some(1), Some(6)));
        assert!(!is_in_quiet_hours(6, Some(1), Some(6)));

        // Wrap-around 22..7 UTC
        assert!(is_in_quiet_hours(22, Some(22), Some(7)));
        assert!(is_in_quiet_hours(23, Some(22), Some(7)));
        assert!(is_in_quiet_hours(0, Some(22), Some(7)));
        assert!(is_in_quiet_hours(6, Some(22), Some(7)));
        assert!(!is_in_quiet_hours(7, Some(22), Some(7)));
        assert!(!is_in_quiet_hours(15, Some(22), Some(7)));
        assert!(!is_in_quiet_hours(21, Some(22), Some(7)));
    }

    #[test]
    fn private_push_and_relay_strip_all_user_text() {
        let payload = PushPayload {
            title: Some("SECRET QUESTION Q9".into()),
            body: Some("Top-secret production architecture details".into()),
            project_id: "prj_123".into(),
            inbox_item_id: "inb_456".into(),
            tier: InboxTier::Blocking,
            wake_only: false,
        };

        let private_dev = PushDevice {
            id: "psh_1".into(),
            principal_id: PrincipalId("prn_1".into()),
            platform: PushPlatform::Fcm,
            device_token: "fcm_tok".into(),
            device_name: "Pixel".into(),
            private_push: true,
            notify_tiers: vec![InboxTier::Blocking],
            quiet_start_hour: None,
            quiet_end_hour: None,
            relay_url: None,
            active: true,
            created_at_ms: 0,
            updated_at_ms: 0,
        };

        let fcm_env = build_provider_envelope(&private_dev, &payload);
        let s = fcm_env.to_string();
        assert!(!s.contains("SECRET QUESTION"));
        assert!(!s.contains("Top-secret"));
        assert!(fcm_env.pointer("/message/notification").is_none());
        assert_eq!(
            fcm_env.pointer("/message/data/wake_only"),
            Some(&json!("true"))
        );

        let relay_env = build_relay_wake_ping(&payload);
        let rs = relay_env.to_string();
        assert!(!rs.contains("SECRET QUESTION"));
        assert!(!rs.contains("Top-secret"));
        assert_eq!(relay_env.get("wake_only"), Some(&json!(true)));
    }
}
