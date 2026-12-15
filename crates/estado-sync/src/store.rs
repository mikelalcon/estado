//! Dedicated SQLite WAL sync metadata, AEAD connector secret, cursor, quarantine, and webhook store.

use crate::aead::{SecretKey, decrypt_secret, encrypt_secret};
use crate::error::{SyncError, SyncResult};
use estado_core::clock::now_ms;
use estado_core::domain::{InboundTrustPolicy, PrincipalKind};
use estado_core::identity::CredentialKind;
use estado_core::ids::{PrincipalId, ProjectId};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use ulid::Ulid;

const SYNC_SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS project_connectors (
    id                   TEXT PRIMARY KEY,
    project_id           TEXT NOT NULL,
    provider             TEXT NOT NULL CHECK (provider IN ('github', 'linear')),
    name                 TEXT NOT NULL,
    config_json          TEXT NOT NULL DEFAULT '{}',
    encrypted_secret     BLOB,
    inbound_trust_policy TEXT NOT NULL DEFAULT 'project_members_only'
                         CHECK (inbound_trust_policy IN ('project_members_only', 'repo_collaborators', 'outbound_only')),
    enabled              INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at_ms        INTEGER NOT NULL,
    updated_at_ms        INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_project_connectors_project ON project_connectors(project_id);

CREATE TABLE IF NOT EXISTS external_links (
    id                 TEXT PRIMARY KEY,
    connector_id       TEXT NOT NULL,
    project_id         TEXT NOT NULL,
    entity_kind        TEXT NOT NULL,
    entity_id          TEXT NOT NULL,
    external_id        TEXT NOT NULL,
    external_url       TEXT NOT NULL,
    external_number    INTEGER,
    base_snapshot_json TEXT NOT NULL DEFAULT '{}',
    last_content_hash  TEXT NOT NULL DEFAULT '',
    last_synced_at_ms  INTEGER NOT NULL,
    UNIQUE (connector_id, entity_kind, entity_id),
    UNIQUE (connector_id, external_id)
);
CREATE INDEX IF NOT EXISTS idx_external_links_project ON external_links(project_id);

CREATE TABLE IF NOT EXISTS sync_cursors (
    connector_id  TEXT NOT NULL,
    stream_name   TEXT NOT NULL,
    cursor_value  TEXT,
    etag          TEXT,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (connector_id, stream_name)
);

CREATE TABLE IF NOT EXISTS sync_quarantine (
    id                     TEXT PRIMARY KEY,
    connector_id           TEXT NOT NULL,
    project_id             TEXT NOT NULL,
    external_id            TEXT NOT NULL,
    external_url           TEXT NOT NULL,
    external_author_id     TEXT NOT NULL,
    external_author_handle TEXT,
    payload_kind           TEXT NOT NULL,
    payload_json           TEXT NOT NULL,
    reason                 TEXT NOT NULL,
    status                 TEXT NOT NULL DEFAULT 'pending'
                           CHECK (status IN ('pending', 'promoted', 'dismissed')),
    decided_by             TEXT,
    decided_at_ms          INTEGER,
    created_at_ms          INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_sync_quarantine_project_status
    ON sync_quarantine(project_id, status, created_at_ms);

CREATE TABLE IF NOT EXISTS webhook_deliveries (
    connector_id   TEXT NOT NULL,
    delivery_id    TEXT NOT NULL,
    event_kind     TEXT NOT NULL,
    received_at_ms INTEGER NOT NULL,
    PRIMARY KEY (connector_id, delivery_id)
);
"#;

const SECRET_FIELD_TOKEN: &str = "token";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncProvider {
    Github,
    Linear,
}

impl SyncProvider {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Linear => "linear",
        }
    }
}

impl FromStr for SyncProvider {
    type Err = SyncError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "github" => Ok(Self::Github),
            "linear" => Ok(Self::Linear),
            _ => Err(SyncError::Validation(format!(
                "invalid sync provider: {s:?} (expected github or linear)"
            ))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuarantineStatus {
    Pending,
    Promoted,
    Dismissed,
}

impl QuarantineStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Promoted => "promoted",
            Self::Dismissed => "dismissed",
        }
    }
}

impl FromStr for QuarantineStatus {
    type Err = SyncError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "pending" => Ok(Self::Pending),
            "promoted" => Ok(Self::Promoted),
            "dismissed" => Ok(Self::Dismissed),
            _ => Err(SyncError::Validation(format!(
                "invalid quarantine status: {s:?}"
            ))),
        }
    }
}

/// Caller identity & credential metadata used to enforce the human-only quarantine air-gap.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallerAuth {
    pub principal_id: PrincipalId,
    pub principal_kind: PrincipalKind,
    pub credential_kind: Option<CredentialKind>,
}

impl CallerAuth {
    pub fn human(principal_id: PrincipalId, credential_kind: Option<CredentialKind>) -> Self {
        Self {
            principal_id,
            principal_kind: PrincipalKind::Human,
            credential_kind,
        }
    }

    pub fn agent(principal_id: PrincipalId, credential_kind: Option<CredentialKind>) -> Self {
        Self {
            principal_id,
            principal_kind: PrincipalKind::Agent,
            credential_kind,
        }
    }

    /// Rejects any agent principal or agent credential token with [`SyncError::Forbidden`].
    pub fn ensure_human(&self) -> SyncResult<()> {
        if self.principal_kind == PrincipalKind::Agent {
            return Err(SyncError::Forbidden(
                "quarantine is strictly human-only; agent principals are forbidden".into(),
            ));
        }
        if self
            .credential_kind
            .is_some_and(CredentialKind::is_agent_token)
        {
            return Err(SyncError::Forbidden(
                "quarantine is strictly human-only; agent tokens are forbidden".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectConnector {
    pub id: String,
    pub project_id: ProjectId,
    pub provider: SyncProvider,
    pub name: String,
    pub config_json: serde_json::Value,
    pub has_secret: bool,
    pub inbound_trust_policy: InboundTrustPolicy,
    pub enabled: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateConnectorInput {
    pub project_id: ProjectId,
    pub provider: SyncProvider,
    pub name: String,
    pub config_json: serde_json::Value,
    pub secret_plaintext: Option<String>,
    pub inbound_trust_policy: InboundTrustPolicy,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalLink {
    pub id: String,
    pub connector_id: String,
    pub project_id: ProjectId,
    pub entity_kind: String,
    pub entity_id: String,
    pub external_id: String,
    pub external_url: String,
    pub external_number: Option<u64>,
    pub base_snapshot_json: serde_json::Value,
    pub last_content_hash: String,
    pub last_synced_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct UpsertExternalLinkInput {
    pub connector_id: String,
    pub project_id: ProjectId,
    pub entity_kind: String,
    pub entity_id: String,
    pub external_id: String,
    pub external_url: String,
    pub external_number: Option<u64>,
    pub base_snapshot_json: serde_json::Value,
    pub last_content_hash: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncCursor {
    pub connector_id: String,
    pub stream_name: String,
    pub cursor_value: Option<String>,
    pub etag: Option<String>,
    pub updated_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarantineItem {
    pub id: String,
    pub connector_id: String,
    pub project_id: ProjectId,
    pub external_id: String,
    pub external_url: String,
    pub external_author_id: String,
    pub external_author_handle: Option<String>,
    pub payload_kind: String,
    pub payload_json: serde_json::Value,
    pub reason: String,
    pub status: QuarantineStatus,
    pub decided_by: Option<PrincipalId>,
    pub decided_at_ms: Option<i64>,
    pub created_at_ms: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct InsertQuarantineInput {
    pub connector_id: String,
    pub project_id: ProjectId,
    pub external_id: String,
    pub external_url: String,
    pub external_author_id: String,
    pub external_author_handle: Option<String>,
    pub payload_kind: String,
    pub payload_json: serde_json::Value,
    pub reason: String,
}

/// Thread-safe SQLite WAL store for Phase 4/5 sync tables.
/// Can point to its own `sync.db` or share the main `estado.db` file safely.
#[derive(Clone)]
pub struct SyncStore {
    conn: Arc<Mutex<Connection>>,
}

impl SyncStore {
    /// Open or create a SQLite WAL sync store at `path`.
    pub fn open(path: &Path) -> SyncResult<Self> {
        let conn = Connection::open(path)?;
        configure_and_migrate(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Open an isolated in-memory sync store (useful for unit tests).
    pub fn open_in_memory() -> SyncResult<Self> {
        let conn = Connection::open_in_memory()?;
        configure_and_migrate(&conn)?;
        Ok(Self {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    fn lock_conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().expect("sync store mutex poisoned")
    }

    // -----------------------------------------------------------------------
    // project_connectors (with AEAD-encrypted secrets)
    // -----------------------------------------------------------------------

    pub fn create_connector(
        &self,
        key: &SecretKey,
        input: CreateConnectorInput,
    ) -> SyncResult<ProjectConnector> {
        let id = format!("con_{}", Ulid::new());
        let now = now_ms();
        let config_str = serde_json::to_string(&input.config_json)?;
        let encrypted_secret = match input.secret_plaintext.as_deref() {
            Some(plain) => Some(encrypt_secret(
                key,
                &id,
                input.project_id.as_str(),
                input.provider.as_str(),
                SECRET_FIELD_TOKEN,
                plain,
            )?),
            None => None,
        };

        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO project_connectors
             (id, project_id, provider, name, config_json, encrypted_secret, inbound_trust_policy, enabled, created_at_ms, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                &id,
                input.project_id.as_str(),
                input.provider.as_str(),
                &input.name,
                &config_str,
                &encrypted_secret,
                input.inbound_trust_policy.as_str(),
                if input.enabled { 1i64 } else { 0i64 },
                now,
                now,
            ],
        )?;

        Ok(ProjectConnector {
            id,
            project_id: input.project_id,
            provider: input.provider,
            name: input.name,
            config_json: input.config_json,
            has_secret: encrypted_secret.is_some(),
            inbound_trust_policy: input.inbound_trust_policy,
            enabled: input.enabled,
            created_at_ms: now,
            updated_at_ms: now,
        })
    }

    pub fn get_connector(&self, connector_id: &str) -> SyncResult<ProjectConnector> {
        let conn = self.lock_conn();
        conn.query_row(
            "SELECT id, project_id, provider, name, config_json, encrypted_secret IS NOT NULL,
                    inbound_trust_policy, enabled, created_at_ms, updated_at_ms
             FROM project_connectors WHERE id = ?1",
            params![connector_id],
            row_to_connector,
        )
        .optional()?
        .ok_or_else(|| SyncError::NotFound(format!("connector {connector_id}")))
    }

    pub fn list_connectors(&self, project_id: &ProjectId) -> SyncResult<Vec<ProjectConnector>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT id, project_id, provider, name, config_json, encrypted_secret IS NOT NULL,
                    inbound_trust_policy, enabled, created_at_ms, updated_at_ms
             FROM project_connectors WHERE project_id = ?1 ORDER BY created_at_ms ASC",
        )?;
        let rows = stmt.query_map(params![project_id.as_str()], row_to_connector)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    /// Decrypt the stored connector secret bound to AAD `"{connector_id}:{project_id}:{provider}:token"`.
    pub fn decrypt_connector_secret(
        &self,
        key: &SecretKey,
        connector_id: &str,
    ) -> SyncResult<Option<String>> {
        let conn = self.lock_conn();
        let row: Option<(String, String, Option<Vec<u8>>)> = conn
            .query_row(
                "SELECT project_id, provider, encrypted_secret FROM project_connectors WHERE id = ?1",
                params![connector_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (project_id, provider, sealed_opt) =
            row.ok_or_else(|| SyncError::NotFound(format!("connector {connector_id}")))?;
        match sealed_opt {
            None => Ok(None),
            Some(sealed) => Ok(Some(decrypt_secret(
                key,
                connector_id,
                &project_id,
                &provider,
                SECRET_FIELD_TOKEN,
                &sealed,
            )?)),
        }
    }

    /// Rotate/replace the connector secret, re-encrypting with a fresh nonce and strict AAD.
    pub fn rotate_connector_secret(
        &self,
        key: &SecretKey,
        connector_id: &str,
        new_plaintext: &str,
    ) -> SyncResult<()> {
        let conn = self.lock_conn();
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT project_id, provider FROM project_connectors WHERE id = ?1",
                params![connector_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (project_id, provider) =
            row.ok_or_else(|| SyncError::NotFound(format!("connector {connector_id}")))?;
        let sealed = encrypt_secret(
            key,
            connector_id,
            &project_id,
            &provider,
            SECRET_FIELD_TOKEN,
            new_plaintext,
        )?;
        conn.execute(
            "UPDATE project_connectors SET encrypted_secret = ?1, updated_at_ms = ?2 WHERE id = ?3",
            params![&sealed, now_ms(), connector_id],
        )?;
        Ok(())
    }

    pub fn update_connector_policy(
        &self,
        connector_id: &str,
        policy: InboundTrustPolicy,
        enabled: bool,
    ) -> SyncResult<ProjectConnector> {
        {
            let conn = self.lock_conn();
            let changed = conn.execute(
                "UPDATE project_connectors
                 SET inbound_trust_policy = ?1, enabled = ?2, updated_at_ms = ?3
                 WHERE id = ?4",
                params![
                    policy.as_str(),
                    if enabled { 1i64 } else { 0i64 },
                    now_ms(),
                    connector_id,
                ],
            )?;
            if changed == 0 {
                return Err(SyncError::NotFound(format!("connector {connector_id}")));
            }
        }
        self.get_connector(connector_id)
    }

    pub fn delete_connector(
        &self,
        project_id: &ProjectId,
        connector_id: &str,
    ) -> SyncResult<bool> {
        let conn = self.lock_conn();
        let changed = conn.execute(
            "DELETE FROM project_connectors WHERE id = ?1 AND project_id = ?2",
            params![connector_id, project_id.as_str()],
        )?;
        Ok(changed > 0)
    }

    // -----------------------------------------------------------------------
    // external_links
    // -----------------------------------------------------------------------

    pub fn upsert_external_link(&self, input: UpsertExternalLinkInput) -> SyncResult<ExternalLink> {
        let now = now_ms();
        let snapshot_str = serde_json::to_string(&input.base_snapshot_json)?;
        let new_id = format!("lnk_{}", Ulid::new());
        let ext_num_i64 = input.external_number.map(|n| n as i64);

        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO external_links
             (id, connector_id, project_id, entity_kind, entity_id, external_id, external_url, external_number,
              base_snapshot_json, last_content_hash, last_synced_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(connector_id, entity_kind, entity_id) DO UPDATE SET
               external_id        = excluded.external_id,
               external_url       = excluded.external_url,
               external_number    = excluded.external_number,
               base_snapshot_json = excluded.base_snapshot_json,
               last_content_hash  = excluded.last_content_hash,
               last_synced_at_ms  = excluded.last_synced_at_ms",
            params![
                &new_id,
                &input.connector_id,
                input.project_id.as_str(),
                &input.entity_kind,
                &input.entity_id,
                &input.external_id,
                &input.external_url,
                ext_num_i64,
                &snapshot_str,
                &input.last_content_hash,
                now,
            ],
        )?;

        conn.query_row(
            "SELECT id, connector_id, project_id, entity_kind, entity_id, external_id, external_url,
                    external_number, base_snapshot_json, last_content_hash, last_synced_at_ms
             FROM external_links
             WHERE connector_id = ?1 AND entity_kind = ?2 AND entity_id = ?3",
            params![&input.connector_id, &input.entity_kind, &input.entity_id],
            row_to_external_link,
        )
        .map_err(SyncError::from)
    }

    pub fn get_link_by_entity(
        &self,
        connector_id: &str,
        entity_kind: &str,
        entity_id: &str,
    ) -> SyncResult<Option<ExternalLink>> {
        let conn = self.lock_conn();
        conn.query_row(
            "SELECT id, connector_id, project_id, entity_kind, entity_id, external_id, external_url,
                    external_number, base_snapshot_json, last_content_hash, last_synced_at_ms
             FROM external_links
             WHERE connector_id = ?1 AND entity_kind = ?2 AND entity_id = ?3",
            params![connector_id, entity_kind, entity_id],
            row_to_external_link,
        )
        .optional()
        .map_err(SyncError::from)
    }

    pub fn get_link_by_external(
        &self,
        connector_id: &str,
        external_id: &str,
    ) -> SyncResult<Option<ExternalLink>> {
        let conn = self.lock_conn();
        conn.query_row(
            "SELECT id, connector_id, project_id, entity_kind, entity_id, external_id, external_url,
                    external_number, base_snapshot_json, last_content_hash, last_synced_at_ms
             FROM external_links
             WHERE connector_id = ?1 AND external_id = ?2",
            params![connector_id, external_id],
            row_to_external_link,
        )
        .optional()
        .map_err(SyncError::from)
    }

    pub fn list_links(&self, connector_id: &str) -> SyncResult<Vec<ExternalLink>> {
        let conn = self.lock_conn();
        let mut stmt = conn.prepare(
            "SELECT id, connector_id, project_id, entity_kind, entity_id, external_id, external_url,
                    external_number, base_snapshot_json, last_content_hash, last_synced_at_ms
             FROM external_links WHERE connector_id = ?1 ORDER BY last_synced_at_ms DESC",
        )?;
        let rows = stmt.query_map(params![connector_id], row_to_external_link)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    // -----------------------------------------------------------------------
    // sync_cursors
    // -----------------------------------------------------------------------

    pub fn get_cursor(
        &self,
        connector_id: &str,
        stream_name: &str,
    ) -> SyncResult<Option<SyncCursor>> {
        let conn = self.lock_conn();
        conn.query_row(
            "SELECT connector_id, stream_name, cursor_value, etag, updated_at_ms
             FROM sync_cursors WHERE connector_id = ?1 AND stream_name = ?2",
            params![connector_id, stream_name],
            |r| {
                Ok(SyncCursor {
                    connector_id: r.get(0)?,
                    stream_name: r.get(1)?,
                    cursor_value: r.get(2)?,
                    etag: r.get(3)?,
                    updated_at_ms: r.get(4)?,
                })
            },
        )
        .optional()
        .map_err(SyncError::from)
    }

    pub fn upsert_cursor(
        &self,
        connector_id: &str,
        stream_name: &str,
        cursor_value: Option<&str>,
        etag: Option<&str>,
    ) -> SyncResult<SyncCursor> {
        let now = now_ms();
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO sync_cursors (connector_id, stream_name, cursor_value, etag, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(connector_id, stream_name) DO UPDATE SET
               cursor_value  = excluded.cursor_value,
               etag          = excluded.etag,
               updated_at_ms = excluded.updated_at_ms",
            params![connector_id, stream_name, cursor_value, etag, now],
        )?;
        Ok(SyncCursor {
            connector_id: connector_id.to_string(),
            stream_name: stream_name.to_string(),
            cursor_value: cursor_value.map(str::to_string),
            etag: etag.map(str::to_string),
            updated_at_ms: now,
        })
    }

    // -----------------------------------------------------------------------
    // sync_quarantine (strictly human-only read/decide air-gap!)
    // -----------------------------------------------------------------------

    /// Insert an untrusted inbound item into the air-gapped quarantine table.
    /// Does NOT touch canonical tasks, messages, events, or FTS5.
    pub fn insert_quarantine(&self, input: InsertQuarantineInput) -> SyncResult<QuarantineItem> {
        let id = format!("qrn_{}", Ulid::new());
        let now = now_ms();
        let payload_str = serde_json::to_string(&input.payload_json)?;
        let conn = self.lock_conn();
        conn.execute(
            "INSERT INTO sync_quarantine
             (id, connector_id, project_id, external_id, external_url, external_author_id,
              external_author_handle, payload_kind, payload_json, reason, status, created_at_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending', ?11)",
            params![
                &id,
                &input.connector_id,
                input.project_id.as_str(),
                &input.external_id,
                &input.external_url,
                &input.external_author_id,
                &input.external_author_handle,
                &input.payload_kind,
                &payload_str,
                &input.reason,
                now,
            ],
        )?;
        Ok(QuarantineItem {
            id,
            connector_id: input.connector_id,
            project_id: input.project_id,
            external_id: input.external_id,
            external_url: input.external_url,
            external_author_id: input.external_author_id,
            external_author_handle: input.external_author_handle,
            payload_kind: input.payload_kind,
            payload_json: input.payload_json,
            reason: input.reason,
            status: QuarantineStatus::Pending,
            decided_by: None,
            decided_at_ms: None,
            created_at_ms: now,
        })
    }

    /// List quarantined items — strictly rejects agent principals and agent tokens!
    pub fn list_quarantine(
        &self,
        caller: &CallerAuth,
        project_id: &ProjectId,
        status: Option<QuarantineStatus>,
    ) -> SyncResult<Vec<QuarantineItem>> {
        caller.ensure_human()?;
        let conn = self.lock_conn();
        let mut out = Vec::new();
        if let Some(st) = status {
            let mut stmt = conn.prepare(
                "SELECT id, connector_id, project_id, external_id, external_url, external_author_id,
                        external_author_handle, payload_kind, payload_json, reason, status,
                        decided_by, decided_at_ms, created_at_ms
                 FROM sync_quarantine
                 WHERE project_id = ?1 AND status = ?2
                 ORDER BY created_at_ms ASC",
            )?;
            let rows = stmt.query_map(params![project_id.as_str(), st.as_str()], row_to_quarantine)?;
            for r in rows {
                out.push(r?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, connector_id, project_id, external_id, external_url, external_author_id,
                        external_author_handle, payload_kind, payload_json, reason, status,
                        decided_by, decided_at_ms, created_at_ms
                 FROM sync_quarantine
                 WHERE project_id = ?1
                 ORDER BY created_at_ms ASC",
            )?;
            let rows = stmt.query_map(params![project_id.as_str()], row_to_quarantine)?;
            for r in rows {
                out.push(r?);
            }
        }
        Ok(out)
    }

    /// Fetch a single quarantined item — strictly rejects agent principals and agent tokens!
    pub fn get_quarantine(&self, caller: &CallerAuth, id: &str) -> SyncResult<QuarantineItem> {
        caller.ensure_human()?;
        let conn = self.lock_conn();
        conn.query_row(
            "SELECT id, connector_id, project_id, external_id, external_url, external_author_id,
                    external_author_handle, payload_kind, payload_json, reason, status,
                    decided_by, decided_at_ms, created_at_ms
             FROM sync_quarantine WHERE id = ?1",
            params![id],
            row_to_quarantine,
        )
        .optional()?
        .ok_or_else(|| SyncError::NotFound(format!("quarantine item {id}")))
    }

    /// Record a human decision (`Promoted` or `Dismissed`) on a pending quarantine item.
    pub fn decide_quarantine(
        &self,
        caller: &CallerAuth,
        id: &str,
        status: QuarantineStatus,
    ) -> SyncResult<QuarantineItem> {
        caller.ensure_human()?;
        if status == QuarantineStatus::Pending {
            return Err(SyncError::Validation(
                "quarantine decision must be promoted or dismissed".into(),
            ));
        }
        let now = now_ms();
        {
            let conn = self.lock_conn();
            let changed = conn.execute(
                "UPDATE sync_quarantine
                 SET status = ?1, decided_by = ?2, decided_at_ms = ?3
                 WHERE id = ?4 AND status = 'pending'",
                params![status.as_str(), caller.principal_id.as_str(), now, id],
            )?;
            if changed == 0 {
                return Err(SyncError::Validation(format!(
                    "quarantine item {id} not found or already decided"
                )));
            }
        }
        self.get_quarantine(caller, id)
    }

    // -----------------------------------------------------------------------
    // webhook_deliveries (idempotent deduplication)
    // -----------------------------------------------------------------------

    /// Record a webhook delivery ID. Returns `Ok(true)` if newly recorded, or `Ok(false)` if already seen.
    pub fn record_webhook_delivery(
        &self,
        connector_id: &str,
        delivery_id: &str,
        event_kind: &str,
    ) -> SyncResult<bool> {
        let conn = self.lock_conn();
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO webhook_deliveries (connector_id, delivery_id, event_kind, received_at_ms)
             VALUES (?1, ?2, ?3, ?4)",
            params![connector_id, delivery_id, event_kind, now_ms()],
        )?;
        Ok(inserted > 0)
    }
}

fn configure_and_migrate(conn: &Connection) -> SyncResult<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )?;
    conn.execute_batch(SYNC_SCHEMA_SQL)?;
    Ok(())
}

fn row_to_connector(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProjectConnector> {
    let provider_s: String = r.get(2)?;
    let config_s: String = r.get(4)?;
    let policy_s: String = r.get(6)?;
    let enabled_i: i64 = r.get(7)?;
    let provider = SyncProvider::from_str(&provider_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(2, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let config_json: serde_json::Value = serde_json::from_str(&config_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let inbound_trust_policy = InboundTrustPolicy::from_str(&policy_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            6,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
        )
    })?;
    Ok(ProjectConnector {
        id: r.get(0)?,
        project_id: ProjectId::from(r.get::<_, String>(1)?),
        provider,
        name: r.get(3)?,
        config_json,
        has_secret: r.get::<_, i64>(5)? != 0,
        inbound_trust_policy,
        enabled: enabled_i != 0,
        created_at_ms: r.get(8)?,
        updated_at_ms: r.get(9)?,
    })
}

fn row_to_external_link(r: &rusqlite::Row<'_>) -> rusqlite::Result<ExternalLink> {
    let ext_num: Option<i64> = r.get(7)?;
    let snap_s: String = r.get(8)?;
    let base_snapshot_json: serde_json::Value = serde_json::from_str(&snap_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(8, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(ExternalLink {
        id: r.get(0)?,
        connector_id: r.get(1)?,
        project_id: ProjectId::from(r.get::<_, String>(2)?),
        entity_kind: r.get(3)?,
        entity_id: r.get(4)?,
        external_id: r.get(5)?,
        external_url: r.get(6)?,
        external_number: ext_num.map(|n| n as u64),
        base_snapshot_json,
        last_content_hash: r.get(9)?,
        last_synced_at_ms: r.get(10)?,
    })
}

fn row_to_quarantine(r: &rusqlite::Row<'_>) -> rusqlite::Result<QuarantineItem> {
    let payload_s: String = r.get(8)?;
    let status_s: String = r.get(10)?;
    let decided_by: Option<String> = r.get(11)?;
    let payload_json: serde_json::Value = serde_json::from_str(&payload_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(8, rusqlite::types::Type::Text, Box::new(e))
    })?;
    let status = QuarantineStatus::from_str(&status_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(10, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(QuarantineItem {
        id: r.get(0)?,
        connector_id: r.get(1)?,
        project_id: ProjectId::from(r.get::<_, String>(2)?),
        external_id: r.get(3)?,
        external_url: r.get(4)?,
        external_author_id: r.get(5)?,
        external_author_handle: r.get(6)?,
        payload_kind: r.get(7)?,
        payload_json,
        reason: r.get(9)?,
        status,
        decided_by: decided_by.map(PrincipalId::from),
        decided_at_ms: r.get(12)?,
        created_at_ms: r.get(13)?,
    })
}
