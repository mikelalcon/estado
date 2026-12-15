//! HTTPS + Web PWA + SSE server (axum/tokio) for Estado v2 (Phase 2 / 76 & Phase 3 / 78).

pub mod auth;
pub mod creds;
pub mod error;
pub mod mdns;
pub mod net;
pub mod patrol_worker;
pub mod revocation;
pub mod routes;
pub mod state;
pub mod static_web;
pub mod tokens;

pub use routes::build_router;
pub use state::{AppState, OAuthProviderClient, OAuthProviderConfig, OAuthUserProfile, ServerConfig, ServerMode};
