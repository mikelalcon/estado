//! HTTPS + Web PWA + SSE server (axum/tokio) for Estado v2 (Phase 2 / 76 & Phase 3 / 78).

pub mod analyst_store;
pub mod auth;
pub mod creds;
pub mod error;
pub mod harness_store;
pub mod logging;
pub mod mdns;
pub mod net;
pub mod patrol_worker;
pub mod push;
pub mod revocation;
pub mod routes;
pub mod state;
pub mod static_web;
pub mod tls_serve;
pub mod tokens;

pub use routes::build_router;
pub use state::{
    AppState, OAuthProviderClient, OAuthProviderConfig, OAuthUserProfile, ServerConfig, ServerMode,
};
