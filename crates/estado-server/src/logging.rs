//! Structured HTTP request tracing middleware for `estado-server`.
//!
//! Guarantees:
//! - Every HTTP request gets a monotonic `req_id` span (`req_id`, `method`, `path`).
//! - Query strings, headers, cookies, and bearer tokens are NEVER logged.
//! - Authenticated principal handles (`@handle`) are attached via `RequestActorSlot`.
//! - Routine health/static fetches log at `DEBUG`; `4xx` at `WARN`; `5xx` at `ERROR`.

use axum::body::Body;
use axum::http::header::{HeaderName, HeaderValue};
use axum::http::{Method, Request};
use axum::middleware::Next;
use axum::response::Response;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tracing::Instrument;

static NEXT_REQ_ID: AtomicU64 = AtomicU64::new(1);
static X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");

/// Request extension populated by `AuthContext` once authentication succeeds.
#[derive(Clone, Default)]
pub struct RequestActorSlot(Arc<Mutex<Option<String>>>);

impl RequestActorSlot {
    pub fn set(&self, actor: String) {
        if let Ok(mut guard) = self.0.lock() {
            *guard = Some(actor);
        }
    }

    pub fn get(&self) -> Option<String> {
        self.0.lock().ok().and_then(|g| g.clone())
    }
}

fn is_quiet_path(path: &str) -> bool {
    path == "/healthz"
        || path == "/favicon.ico"
        || path.starts_with("/assets/")
        || path.ends_with(".js")
        || path.ends_with(".css")
        || path.ends_with(".svg")
        || path.ends_with(".png")
        || path.ends_with(".ico")
}

pub async fn http_trace_middleware(mut req: Request<Body>, next: Next) -> Response {
    let req_id = NEXT_REQ_ID.fetch_add(1, Ordering::Relaxed);
    let method = req.method().clone();
    // Strictly path only — never log query strings (which may carry invite/oauth/pair codes).
    let path = req.uri().path().to_string();

    let actor_slot = RequestActorSlot::default();
    req.extensions_mut().insert(actor_slot.clone());

    let span = tracing::info_span!(
        "http",
        req_id = req_id,
        method = %method,
        path = %path,
    );

    let start = Instant::now();
    let mut response = next.run(req).instrument(span.clone()).await;
    if let Ok(val) = HeaderValue::from_str(&format!("req-{req_id}")) {
        response.headers_mut().insert(X_REQUEST_ID.clone(), val);
    }
    let latency_ms = start.elapsed().as_millis() as u64;
    let status = response.status();
    let status_code = status.as_u16();
    let actor = actor_slot.get().unwrap_or_else(|| "-".to_string());

    let _entered = span.enter();
    if status.is_server_error() {
        tracing::error!(
            status = status_code,
            latency_ms,
            actor = %actor,
            "http request failed"
        );
    } else if status.is_client_error() {
        if status_code == 401 && method == Method::GET && path == "/v1/auth/me" {
            tracing::debug!(
                status = status_code,
                latency_ms,
                actor = %actor,
                "unauthenticated session probe"
            );
        } else {
            tracing::warn!(
                status = status_code,
                latency_ms,
                actor = %actor,
                "http request rejected"
            );
        }
    } else if is_quiet_path(&path) {
        tracing::debug!(
            status = status_code,
            latency_ms,
            actor = %actor,
            "http request"
        );
    } else {
        tracing::info!(
            status = status_code,
            latency_ms,
            actor = %actor,
            "http request"
        );
    }

    response
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_path_matches_health_and_static_assets_only() {
        assert!(is_quiet_path("/healthz"));
        assert!(is_quiet_path("/favicon.ico"));
        assert!(is_quiet_path("/assets/index-1234.js"));
        assert!(is_quiet_path("/styles.css"));
        assert!(!is_quiet_path("/v1/projects"));
        assert!(!is_quiet_path("/v1/auth/me"));
        assert!(!is_quiet_path("/"));
    }

    #[test]
    fn request_actor_slot_round_trips_handle() {
        let slot = RequestActorSlot::default();
        assert_eq!(slot.get(), None);
        let cloned = slot.clone();
        cloned.set("@alice".to_string());
        assert_eq!(slot.get().as_deref(), Some("@alice"));
    }
}
