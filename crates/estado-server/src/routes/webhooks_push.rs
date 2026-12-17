//! Hosted GitHub/Linear Webhooks & Per-Principal Mobile Push HTTP routes (Phase 5 / 83).

use crate::auth::AuthContext;
use crate::error::{ApiError, ApiResult};
use crate::push::{
    DispatchContext, MockPushTransport, PushDeliveryRecord, PushDeliveryStatus, PushDevice,
    PushDispatcher, PushPayload, PushPlatform, PushStore, RegisterPushDeviceInput,
};
use crate::state::AppState;
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use estado_core::clock;
use estado_core::identity::InboxTier;
use estado_sync::aead::SecretKey;
use estado_sync::error::SyncError;
use estado_sync::store::{ProjectConnector, SyncProvider, SyncStore};
use estado_sync::webhooks::{
    WebhookOutcome, parse_github_webhook, parse_linear_webhook, process_verified_webhook,
    verify_github_signature, verify_linear_signature,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
use ulid::Ulid;

pub fn router() -> Router<AppState> {
    Router::new()
        // Hosted HMAC-verified webhooks (no Bearer/Cookie auth — authenticated by HMAC-SHA256)
        .route("/v1/webhooks/github/{connector_id}", post(github_webhook))
        .route("/v1/webhooks/linear/{connector_id}", post(linear_webhook))
        // Per-principal mobile push management (strictly human principals only)
        .route(
            "/v1/push/devices",
            post(register_push_device).get(list_push_devices),
        )
        .route("/v1/push/devices/{device_id}", delete(delete_push_device))
        .route("/v1/push/deliveries", get(list_push_deliveries))
        .route("/v1/push/test", post(send_test_push))
}

fn require_db_path(state: &AppState) -> ApiResult<PathBuf> {
    state
        .storage
        .db_path()
        .map(|p| p.to_path_buf())
        .ok_or_else(|| ApiError::Internal("storage backend does not expose sqlite db_path".into()))
}

fn ensure_human_caller(auth: &AuthContext) -> ApiResult<()> {
    if !auth.is_human() {
        return Err(ApiError::Forbidden(
            "mobile push management is restricted to human principals".into(),
        ));
    }
    Ok(())
}

fn map_sync_error(err: SyncError) -> ApiError {
    match err {
        SyncError::NotFound(m) => ApiError::NotFound(m),
        SyncError::Forbidden(m) => ApiError::Forbidden(m),
        SyncError::Validation(m) => ApiError::BadRequest(m),
        SyncError::Serialization(e) => ApiError::BadRequest(format!("invalid webhook JSON: {e}")),
        other => ApiError::Internal(other.to_string()),
    }
}

fn resolve_webhook_secret(
    sync_store: &SyncStore,
    connector: &ProjectConnector,
) -> ApiResult<String> {
    if let Some(s) = connector
        .config_json
        .get("webhook_secret")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Ok(s.to_string());
    }

    if connector.has_secret
        && let Ok(key_b64) = std::env::var("ESTADO_SYNC_SECRET_KEY")
        && let Ok(key) = SecretKey::from_base64(&key_b64)
        && let Ok(Some(plain)) = sync_store.decrypt_connector_secret(&key, &connector.id)
        && !plain.is_empty()
    {
        return Ok(plain);
    }

    let scoped_env = format!("ESTADO_WEBHOOK_SECRET_{}", connector.id);
    if let Ok(s) = std::env::var(&scoped_env)
        && !s.is_empty()
    {
        return Ok(s);
    }
    if let Ok(s) = std::env::var("ESTADO_WEBHOOK_SECRET")
        && !s.is_empty()
    {
        return Ok(s);
    }

    Err(ApiError::Unauthorized(
        "webhook signing secret is not configured for this connector".into(),
    ))
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

#[derive(Serialize)]
struct WebhookHttpResponse {
    status: &'static str,
    delivery_id: String,
    processed: usize,
    tasks_created: usize,
    tasks_updated: usize,
    comments_ingested: usize,
    quarantined: usize,
    dropped_outbound_only: usize,
    echo_suppressed: usize,
    clamped_to_in_review: usize,
    duplicate: bool,
}

impl From<WebhookOutcome> for WebhookHttpResponse {
    fn from(outcome: WebhookOutcome) -> Self {
        match outcome {
            WebhookOutcome::Duplicate { delivery_id } => Self {
                status: "duplicate",
                delivery_id,
                processed: 0,
                tasks_created: 0,
                tasks_updated: 0,
                comments_ingested: 0,
                quarantined: 0,
                dropped_outbound_only: 0,
                echo_suppressed: 0,
                clamped_to_in_review: 0,
                duplicate: true,
            },
            WebhookOutcome::Processed {
                delivery_id,
                tasks_created,
                tasks_updated,
                comments_ingested,
                quarantined,
                dropped_outbound_only,
                echo_suppressed,
                clamped_to_in_review,
                ..
            } => Self {
                status: "processed",
                delivery_id,
                processed: tasks_created + tasks_updated + comments_ingested,
                tasks_created,
                tasks_updated,
                comments_ingested,
                quarantined,
                dropped_outbound_only,
                echo_suppressed,
                clamped_to_in_review,
                duplicate: false,
            },
        }
    }
}

// ===========================================================================
// 1. Hosted Webhooks (GitHub & Linear HMAC-SHA256 Verified)
// ===========================================================================

async fn github_webhook(
    State(state): State<AppState>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
    raw_body: Bytes,
) -> ApiResult<Json<WebhookHttpResponse>> {
    let Some(signature) = header_str(&headers, "x-hub-signature-256").map(str::to_string) else {
        tracing::warn!(
            provider = "github",
            connector_id = %connector_id,
            reason = "missing_signature",
            "webhook rejected"
        );
        return Err(ApiError::Unauthorized(
            "missing X-Hub-Signature-256 header".into(),
        ));
    };
    let delivery_id = header_str(&headers, "x-github-delivery")
        .ok_or_else(|| ApiError::BadRequest("missing X-GitHub-Delivery header".into()))?
        .to_string();
    let event_name = header_str(&headers, "x-github-event")
        .ok_or_else(|| ApiError::BadRequest("missing X-GitHub-Event header".into()))?
        .to_string();

    let db_path = require_db_path(&state)?;
    let cid_log = connector_id.clone();
    let event_log = event_name.clone();
    let outcome = state
        .blocking(move |store| {
            let sync_store = SyncStore::open(&db_path).map_err(map_sync_error)?;
            let connector = sync_store
                .get_connector(&connector_id)
                .map_err(map_sync_error)?;
            if connector.provider != SyncProvider::Github {
                tracing::warn!(
                    provider = "github",
                    connector_id = %connector_id,
                    actual_provider = ?connector.provider,
                    reason = "provider_mismatch",
                    "webhook rejected"
                );
                return Err(ApiError::BadRequest(format!(
                    "connector {connector_id} is not a github connector"
                )));
            }
            if !connector.enabled {
                tracing::warn!(
                    provider = "github",
                    connector_id = %connector_id,
                    project_id = %connector.project_id.0,
                    reason = "connector_disabled",
                    "webhook rejected"
                );
                return Err(ApiError::Forbidden(format!(
                    "connector {connector_id} is disabled"
                )));
            }

            let secret = match resolve_webhook_secret(&sync_store, &connector) {
                Ok(s) => s,
                Err(err) => {
                    tracing::warn!(
                        provider = "github",
                        connector_id = %connector_id,
                        project_id = %connector.project_id.0,
                        reason = "missing_secret",
                        "webhook rejected"
                    );
                    return Err(err);
                }
            };
            if !verify_github_signature(&secret, &raw_body, &signature) {
                tracing::warn!(
                    provider = "github",
                    connector_id = %connector_id,
                    project_id = %connector.project_id.0,
                    delivery_id = %delivery_id,
                    reason = "invalid_signature",
                    "webhook signature verification failed"
                );
                return Err(ApiError::Unauthorized(
                    "invalid GitHub webhook HMAC-SHA256 signature".into(),
                ));
            }

            let parsed = parse_github_webhook(&delivery_id, &event_name, &raw_body)
                .map_err(map_sync_error)?;
            process_verified_webhook(
                &sync_store,
                store.as_ref(),
                &connector.id,
                &connector.project_id,
                connector.inbound_trust_policy,
                &delivery_id,
                parsed,
                |_| false,
            )
            .map_err(map_sync_error)
        })
        .await?;

    let resp: WebhookHttpResponse = outcome.into();
    if resp.duplicate {
        tracing::debug!(
            provider = "github",
            connector_id = %cid_log,
            event = %event_log,
            delivery_id = %resp.delivery_id,
            "duplicate webhook delivery ignored"
        );
    } else {
        tracing::info!(
            provider = "github",
            connector_id = %cid_log,
            event = %event_log,
            delivery_id = %resp.delivery_id,
            tasks_created = resp.tasks_created,
            tasks_updated = resp.tasks_updated,
            comments_ingested = resp.comments_ingested,
            quarantined = resp.quarantined,
            echo_suppressed = resp.echo_suppressed,
            "webhook processed"
        );
        if resp.quarantined > 0 {
            tracing::warn!(
                provider = "github",
                connector_id = %cid_log,
                delivery_id = %resp.delivery_id,
                quarantined = resp.quarantined,
                "webhook created quarantine items"
            );
        }
    }

    Ok(Json(resp))
}

async fn linear_webhook(
    State(state): State<AppState>,
    Path(connector_id): Path<String>,
    headers: HeaderMap,
    raw_body: Bytes,
) -> ApiResult<Json<WebhookHttpResponse>> {
    let Some(signature) = header_str(&headers, "linear-signature").map(str::to_string) else {
        tracing::warn!(
            provider = "linear",
            connector_id = %connector_id,
            reason = "missing_signature",
            "webhook rejected"
        );
        return Err(ApiError::Unauthorized(
            "missing Linear-Signature header".into(),
        ));
    };
    let header_delivery_id = header_str(&headers, "linear-delivery").map(str::to_string);

    let db_path = require_db_path(&state)?;
    let cid_log = connector_id.clone();
    let outcome = state
        .blocking(move |store| {
            let sync_store = SyncStore::open(&db_path).map_err(map_sync_error)?;
            let connector = sync_store
                .get_connector(&connector_id)
                .map_err(map_sync_error)?;
            if connector.provider != SyncProvider::Linear {
                tracing::warn!(
                    provider = "linear",
                    connector_id = %connector_id,
                    actual_provider = ?connector.provider,
                    reason = "provider_mismatch",
                    "webhook rejected"
                );
                return Err(ApiError::BadRequest(format!(
                    "connector {connector_id} is not a linear connector"
                )));
            }
            if !connector.enabled {
                tracing::warn!(
                    provider = "linear",
                    connector_id = %connector_id,
                    project_id = %connector.project_id.0,
                    reason = "connector_disabled",
                    "webhook rejected"
                );
                return Err(ApiError::Forbidden(format!(
                    "connector {connector_id} is disabled"
                )));
            }

            let secret = match resolve_webhook_secret(&sync_store, &connector) {
                Ok(s) => s,
                Err(err) => {
                    tracing::warn!(
                        provider = "linear",
                        connector_id = %connector_id,
                        project_id = %connector.project_id.0,
                        reason = "missing_secret",
                        "webhook rejected"
                    );
                    return Err(err);
                }
            };
            if !verify_linear_signature(&secret, &raw_body, &signature) {
                tracing::warn!(
                    provider = "linear",
                    connector_id = %connector_id,
                    project_id = %connector.project_id.0,
                    reason = "invalid_signature",
                    "webhook signature verification failed"
                );
                return Err(ApiError::Unauthorized(
                    "invalid Linear webhook HMAC-SHA256 signature".into(),
                ));
            }

            let delivery_id = match header_delivery_id {
                Some(id) => id,
                None => {
                    let v: Value = serde_json::from_slice(&raw_body).map_err(|e| {
                        ApiError::BadRequest(format!("invalid Linear webhook JSON: {e}"))
                    })?;
                    v.get("webhookId")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_string)
                        .ok_or_else(|| {
                            ApiError::BadRequest(
                                "missing Linear-Delivery header or webhookId field".into(),
                            )
                        })?
                }
            };

            let parsed = parse_linear_webhook(&delivery_id, &raw_body).map_err(map_sync_error)?;
            process_verified_webhook(
                &sync_store,
                store.as_ref(),
                &connector.id,
                &connector.project_id,
                connector.inbound_trust_policy,
                &delivery_id,
                parsed,
                |_| false,
            )
            .map_err(map_sync_error)
        })
        .await?;

    let resp: WebhookHttpResponse = outcome.into();
    if resp.duplicate {
        tracing::debug!(
            provider = "linear",
            connector_id = %cid_log,
            delivery_id = %resp.delivery_id,
            "duplicate webhook delivery ignored"
        );
    } else {
        tracing::info!(
            provider = "linear",
            connector_id = %cid_log,
            delivery_id = %resp.delivery_id,
            tasks_created = resp.tasks_created,
            tasks_updated = resp.tasks_updated,
            comments_ingested = resp.comments_ingested,
            quarantined = resp.quarantined,
            echo_suppressed = resp.echo_suppressed,
            "webhook processed"
        );
        if resp.quarantined > 0 {
            tracing::warn!(
                provider = "linear",
                connector_id = %cid_log,
                delivery_id = %resp.delivery_id,
                quarantined = resp.quarantined,
                "webhook created quarantine items"
            );
        }
    }

    Ok(Json(resp))
}

// ===========================================================================
// 2. Per-Principal Mobile Push Device Management & Test Dispatch (Human-Only)
// ===========================================================================

#[derive(Deserialize)]
struct RegisterPushDeviceReq {
    platform: PushPlatform,
    device_token: String,
    device_name: String,
    #[serde(default)]
    private_push: bool,
    notify_tiers: Option<Vec<InboxTier>>,
    quiet_start_hour: Option<u8>,
    quiet_end_hour: Option<u8>,
    relay_url: Option<String>,
}

async fn register_push_device(
    State(state): State<AppState>,
    auth: AuthContext,
    Json(req): Json<RegisterPushDeviceReq>,
) -> ApiResult<(StatusCode, Json<PushDevice>)> {
    ensure_human_caller(&auth)?;
    let db_path = require_db_path(&state)?;
    let principal_id = auth.principal.id;
    let actor_handle = auth.principal.handle;

    let device = state
        .blocking(move |_| {
            let push_store = PushStore::open(&db_path)?;
            push_store.register_device(RegisterPushDeviceInput {
                principal_id,
                platform: req.platform,
                device_token: req.device_token,
                device_name: req.device_name,
                private_push: req.private_push,
                notify_tiers: req.notify_tiers,
                quiet_start_hour: req.quiet_start_hour,
                quiet_end_hour: req.quiet_end_hour,
                relay_url: req.relay_url,
            })
        })
        .await?;

    tracing::info!(
        actor = %format!("@{actor_handle}"),
        device_id = %device.id,
        platform = device.platform.as_str(),
        private_push = device.private_push,
        "push device registered"
    );

    Ok((StatusCode::CREATED, Json(device)))
}

async fn list_push_devices(
    State(state): State<AppState>,
    auth: AuthContext,
) -> ApiResult<Json<Vec<PushDevice>>> {
    ensure_human_caller(&auth)?;
    let db_path = require_db_path(&state)?;
    let principal_id = auth.principal.id;

    let devices = state
        .blocking(move |_| {
            let push_store = PushStore::open(&db_path)?;
            push_store.list_devices(&principal_id)
        })
        .await?;

    Ok(Json(devices))
}

async fn delete_push_device(
    State(state): State<AppState>,
    auth: AuthContext,
    Path(device_id): Path<String>,
) -> ApiResult<Json<Value>> {
    ensure_human_caller(&auth)?;
    let db_path = require_db_path(&state)?;
    let principal_id = auth.principal.id;
    let actor_handle = auth.principal.handle;
    let did = device_id.clone();

    state
        .blocking(move |_| {
            let push_store = PushStore::open(&db_path)?;
            push_store.delete_device(&did, &principal_id)
        })
        .await?;

    tracing::info!(
        actor = %format!("@{actor_handle}"),
        device_id = %device_id,
        "push device deleted"
    );

    Ok(Json(json!({
        "deleted": true,
        "device_id": device_id,
    })))
}

#[derive(Deserialize)]
struct ListDeliveriesQuery {
    limit: Option<usize>,
}

async fn list_push_deliveries(
    State(state): State<AppState>,
    auth: AuthContext,
    Query(query): Query<ListDeliveriesQuery>,
) -> ApiResult<Json<Vec<PushDeliveryRecord>>> {
    ensure_human_caller(&auth)?;
    let db_path = require_db_path(&state)?;
    let principal_id = auth.principal.id;
    let limit = query.limit.unwrap_or(50);

    let deliveries = state
        .blocking(move |_| {
            let push_store = PushStore::open(&db_path)?;
            push_store.list_deliveries(&principal_id, limit)
        })
        .await?;

    Ok(Json(deliveries))
}

#[derive(Default, Deserialize)]
struct TestPushReq {
    project_id: Option<String>,
    inbox_item_id: Option<String>,
    tier: Option<InboxTier>,
    title: Option<String>,
    body: Option<String>,
    current_utc_hour: Option<u8>,
    #[serde(default)]
    wake_only: bool,
}

async fn send_test_push(
    State(state): State<AppState>,
    auth: AuthContext,
    req: Option<Json<TestPushReq>>,
) -> ApiResult<Json<Value>> {
    ensure_human_caller(&auth)?;
    let req = req.map(|j| j.0).unwrap_or_default();
    if let Some(h) = req.current_utc_hour
        && h > 23
    {
        return Err(ApiError::BadRequest(
            "current_utc_hour must be between 0 and 23".into(),
        ));
    }

    let db_path = require_db_path(&state)?;
    let push_store = tokio::task::spawn_blocking(move || PushStore::open(&db_path))
        .await
        .map_err(|e| ApiError::Internal(format!("join error opening push store: {e}")))??;

    let has_active_sse = state.revocations.active_stream_count() > 0;
    let ctx = DispatchContext {
        now_ms: clock::now_ms(),
        current_utc_hour: req.current_utc_hour,
        has_active_sse,
        last_sse_activity_ms: None,
    };
    let payload = PushPayload {
        title: req
            .title
            .or_else(|| Some("Estado Test Notification".into())),
        body: req
            .body
            .or_else(|| Some("Calm mobile push policy verification".into())),
        project_id: req.project_id.unwrap_or_else(|| "prj_test".into()),
        inbox_item_id: req
            .inbox_item_id
            .unwrap_or_else(|| format!("inb_test_{}", Ulid::new())),
        tier: req.tier.unwrap_or(InboxTier::Blocking),
        wake_only: req.wake_only,
    };

    let transport = MockPushTransport::new();
    let dispatcher = PushDispatcher::new(push_store, transport.clone());
    let deliveries = dispatcher
        .dispatch_for_principal(&auth.principal.id, &payload, &ctx)
        .await?;

    let mut sent_count = 0usize;
    let mut failed_count = 0usize;
    for d in &deliveries {
        match d.status {
            PushDeliveryStatus::Sent => sent_count += 1,
            PushDeliveryStatus::Failed => {
                failed_count += 1;
                tracing::warn!(
                    actor = %format!("@{}", auth.principal.handle),
                    device_id = %d.device_id,
                    error = ?d.error,
                    "push delivery failed"
                );
            }
            _ => {}
        }
    }
    tracing::info!(
        actor = %format!("@{}", auth.principal.handle),
        total = deliveries.len(),
        sent = sent_count,
        failed = failed_count,
        has_active_sse,
        "test push dispatched"
    );

    Ok(Json(json!({
        "deliveries": deliveries,
        "dispatched_envelopes": transport.sent_envelopes(),
        "has_active_sse": has_active_sse,
    })))
}
