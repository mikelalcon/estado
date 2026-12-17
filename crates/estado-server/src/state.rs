//! Shared Axum `AppState`, `ServerConfig`, pluggable OAuth provider client, and inbox notifier.

use crate::error::{ApiError, ApiResult};
use crate::revocation::RevocationRegistry;
use estado_core::ids::PrincipalId;
use estado_core::storage::Storage;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerMode {
    #[default]
    LocalSolo,
    Team,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OAuthProviderConfig {
    pub client_id: String,
    pub client_secret: String,
    pub auth_url: String,
    pub token_url: String,
    pub userinfo_url: String,
    pub scopes: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct ServerConfig {
    pub mode: ServerMode,
    pub public_base_url: String,
    pub allowed_origins: Vec<String>,
    pub secure_cookies: bool,
    pub sliding_touch_debounce_secs: i64,
    pub github_oauth: Option<OAuthProviderConfig>,
    pub google_oauth: Option<OAuthProviderConfig>,
    pub webauthn_rp_id: String,
    pub webauthn_rp_origin: String,
    pub patrol_sweep_secs: u64,
    pub web_dist_dir: Option<std::path::PathBuf>,
    pub disable_web: bool,
    pub lan_tls_setup: Option<crate::tls_serve::LanTlsSetup>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            mode: ServerMode::LocalSolo,
            public_base_url: "http://127.0.0.1:7420".into(),
            allowed_origins: vec![
                "http://127.0.0.1:7420".into(),
                "http://localhost:7420".into(),
                "https://127.0.0.1:7420".into(),
                "https://localhost:7420".into(),
            ],
            secure_cookies: false,
            sliding_touch_debounce_secs: 300,
            github_oauth: None,
            google_oauth: None,
            webauthn_rp_id: "localhost".into(),
            webauthn_rp_origin: "http://localhost:7420".into(),
            patrol_sweep_secs: 30,
            web_dist_dir: None,
            disable_web: false,
            lan_tls_setup: None,
        }
    }
}

/// Verified profile returned by an OAuth2/OIDC provider during authorization-code exchange.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OAuthUserProfile {
    pub provider: String,
    pub external_user_id: String,
    pub handle_hint: Option<String>,
    pub display_name: String,
    pub email: Option<String>,
    pub email_verified: bool,
    pub avatar_url: Option<String>,
}

/// Pluggable async OAuth2/OIDC code-exchange client (allows deterministic mock providers in tests).
pub trait OAuthProviderClient: Send + Sync + 'static {
    fn exchange_code<'a>(
        &'a self,
        provider: &'a str,
        cfg: &'a OAuthProviderConfig,
        code: &'a str,
        pkce_verifier: &'a str,
        redirect_uri: &'a str,
        expected_nonce: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = ApiResult<OAuthUserProfile>> + Send + 'a>>;
}

/// Default placeholder OAuth client when no live HTTP transport is attached.
pub struct UnconfiguredOAuthClient;

impl OAuthProviderClient for UnconfiguredOAuthClient {
    fn exchange_code<'a>(
        &'a self,
        provider: &'a str,
        _cfg: &'a OAuthProviderConfig,
        _code: &'a str,
        _pkce_verifier: &'a str,
        _redirect_uri: &'a str,
        _expected_nonce: Option<&'a str>,
    ) -> Pin<Box<dyn Future<Output = ApiResult<OAuthUserProfile>> + Send + 'a>> {
        let p = provider.to_string();
        Box::pin(async move {
            Err(ApiError::BadRequest(format!(
                "OAuth provider {p} HTTP transport is not configured on this server"
            )))
        })
    }
}

/// Ephemeral WebAuthn registration/authentication challenge entry.
#[derive(Clone, Debug)]
pub struct PasskeyChallenge {
    pub challenge_b64: String,
    pub principal_id: Option<PrincipalId>,
    pub invite_id: Option<String>,
    pub suggested_handle: Option<String>,
    pub is_registration: bool,
    pub expires_at_ms: i64,
}

/// Per-principal in-process wake-up notifier for live SSE inbox streams.
#[derive(Default)]
pub struct InboxNotifier {
    channels: Mutex<HashMap<String, broadcast::Sender<String>>>,
}

impl InboxNotifier {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe(&self, principal_id: &PrincipalId) -> broadcast::Receiver<String> {
        let mut map = self.channels.lock().unwrap_or_else(|e| e.into_inner());
        let tx = map
            .entry(principal_id.0.clone())
            .or_insert_with(|| broadcast::channel(64).0);
        tx.subscribe()
    }

    pub fn notify(&self, principal_id: &PrincipalId, item_id: String) {
        let map = self.channels.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(tx) = map.get(&principal_id.0) {
            let _ = tx.send(item_id);
        }
    }
}

/// Shared slot holding an optional `(sha256_hash, expires_at_ms)` bootstrap secret.
pub type BootstrapSecretSlot = Arc<Mutex<Option<(Vec<u8>, i64)>>>;

/// Shared application state cloned into every Axum handler.
#[derive(Clone)]
pub struct AppState {
    pub storage: Arc<dyn Storage>,
    pub revocations: Arc<RevocationRegistry>,
    pub config: Arc<ServerConfig>,
    pub bootstrap_secret: BootstrapSecretSlot,
    pub passkey_challenges: Arc<Mutex<HashMap<String, PasskeyChallenge>>>,
    pub oauth_client: Arc<dyn OAuthProviderClient>,
    pub inbox_notifier: Arc<InboxNotifier>,
}

impl AppState {
    pub fn new(storage: Arc<dyn Storage>, config: ServerConfig) -> Self {
        // Clear any pre-restart `listening`/`active` presence rows persisted in SQLite so
        // unreachable agents never appear connected after a server restart.
        match storage.reset_all_presence_offline() {
            Ok(reset_count) if reset_count > 0 => {
                tracing::info!(
                    reset_count,
                    "reset stale agent presence to offline on startup"
                );
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(error = %err, "failed to reset stale agent presence on startup");
            }
        }
        Self {
            storage,
            revocations: Arc::new(RevocationRegistry::new()),
            config: Arc::new(config),
            bootstrap_secret: Arc::new(Mutex::new(None)),
            passkey_challenges: Arc::new(Mutex::new(HashMap::new())),
            oauth_client: Arc::new(UnconfiguredOAuthClient),
            inbox_notifier: Arc::new(InboxNotifier::new()),
        }
    }

    pub fn with_oauth_client(mut self, client: Arc<dyn OAuthProviderClient>) -> Self {
        self.oauth_client = client;
        self
    }

    /// Run a synchronous `Storage` call on Tokio's blocking pool.
    pub async fn blocking<F, T>(&self, f: F) -> ApiResult<T>
    where
        F: FnOnce(Arc<dyn Storage>) -> ApiResult<T> + Send + 'static,
        T: Send + 'static,
    {
        let store = Arc::clone(&self.storage);
        tokio::task::spawn_blocking(move || f(store))
            .await
            .map_err(|e| ApiError::Internal(format!("blocking task join error: {e}")))?
    }
}
