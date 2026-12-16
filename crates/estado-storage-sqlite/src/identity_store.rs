//! SQLite implementation of `IdentityStore`: principals, RBAC memberships, external identities,
//! passkeys, credentials, QR pairing codes, invites, RFC 8628 device codes, and OAuth state.

use crate::SqliteStorage;
use crate::helpers::{append_event, parse_enum, parse_json_vec, row_to_principal, to_json_str};
use crate::pool::map_sql_err;
use estado_core::clock;
use estado_core::domain::{ActorContext, Principal};
use estado_core::error::{StorageError, StorageResult};
use estado_core::identity::{
    CredentialRecord, DeviceCodeRecord, DeviceCodeStatus, ExternalIdentity, InviteRecord,
    OAuthStateRecord, PasskeyCredential, ProjectMembership, ProjectRole, ServerRole,
};
use estado_core::ids::{PrincipalId, ProjectId};
use estado_core::storage::{
    CreateCredentialInput, CreateDeviceCodeInput, CreateInviteInput, IdentityStore,
    LinkExternalIdentityInput,
};
use rusqlite::{OptionalExtension, Row, params};
use serde_json::json;

fn row_to_membership(r: &Row<'_>) -> rusqlite::Result<ProjectMembership> {
    let role_s: String = r.get("role")?;
    Ok(ProjectMembership {
        project_id: ProjectId(r.get("project_id")?),
        principal_id: PrincipalId(r.get("principal_id")?),
        role: parse_enum(&role_s)?,
        added_by: r.get::<_, Option<String>>("added_by")?.map(PrincipalId),
        created_at_ms: r.get("created_at_ms")?,
    })
}

fn row_to_external_identity(r: &Row<'_>) -> rusqlite::Result<ExternalIdentity> {
    let verified: i64 = r.get("verified")?;
    Ok(ExternalIdentity {
        id: r.get("id")?,
        principal_id: PrincipalId(r.get("principal_id")?),
        provider: r.get("provider")?,
        external_user_id: r.get("external_user_id")?,
        external_handle: r.get("external_handle")?,
        email: r.get("email")?,
        verified: verified != 0,
        linked_at_ms: r.get("linked_at_ms")?,
    })
}

fn row_to_passkey(r: &Row<'_>) -> rusqlite::Result<PasskeyCredential> {
    let sign_count: i64 = r.get("sign_count")?;
    Ok(PasskeyCredential {
        credential_id: r.get("credential_id")?,
        principal_id: PrincipalId(r.get("principal_id")?),
        name: r.get("name")?,
        passkey_json: r.get("passkey_json")?,
        sign_count: sign_count.max(0) as u32,
        created_at_ms: r.get("created_at_ms")?,
        last_used_at_ms: r.get("last_used_at_ms")?,
    })
}

fn parse_optional_json(raw: Option<String>) -> rusqlite::Result<Option<serde_json::Value>> {
    match raw {
        Some(s) => serde_json::from_str(&s).map(Some).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        }),
        None => Ok(None),
    }
}

fn row_to_credential(r: &Row<'_>) -> rusqlite::Result<CredentialRecord> {
    let kind_s: String = r.get("kind")?;
    let scopes_s: String = r.get("scopes_json")?;
    let policy_s: Option<String> = r.get("policy_json")?;
    Ok(CredentialRecord {
        id: r.get("id")?,
        principal_id: PrincipalId(r.get("principal_id")?),
        owner_principal_id: r
            .get::<_, Option<String>>("owner_principal_id")?
            .map(PrincipalId),
        kind: parse_enum(&kind_s)?,
        token_prefix: r.get("token_prefix")?,
        name: r.get("name")?,
        scopes: parse_json_vec(&scopes_s)?,
        project_id: r.get::<_, Option<String>>("project_id")?.map(ProjectId),
        session_id: r.get("session_id")?,
        parent_session_id: r.get("parent_session_id")?,
        parent_credential_id: r.get("parent_credential_id")?,
        policy_json: parse_optional_json(policy_s)?,
        sliding_ttl_secs: r.get("sliding_ttl_secs")?,
        idle_expires_at_ms: r.get("idle_expires_at_ms")?,
        absolute_expires_at_ms: r.get("absolute_expires_at_ms")?,
        last_used_at_ms: r.get("last_used_at_ms")?,
        revoked_at_ms: r.get("revoked_at_ms")?,
        revoked_by: r.get::<_, Option<String>>("revoked_by")?.map(PrincipalId),
        created_at_ms: r.get("created_at_ms")?,
    })
}

fn row_to_invite(r: &Row<'_>) -> rusqlite::Result<InviteRecord> {
    let sr: String = r.get("server_role")?;
    let pr: Option<String> = r.get("project_role")?;
    Ok(InviteRecord {
        id: r.get("id")?,
        server_role: parse_enum(&sr)?,
        project_id: r.get::<_, Option<String>>("project_id")?.map(ProjectId),
        project_role: match pr {
            Some(s) => Some(parse_enum(&s)?),
            None => None,
        },
        suggested_handle: r.get("suggested_handle")?,
        email_hint: r.get("email_hint")?,
        created_by: PrincipalId(r.get("created_by")?),
        expires_at_ms: r.get("expires_at_ms")?,
        consumed_at_ms: r.get("consumed_at_ms")?,
        consumed_by: r.get::<_, Option<String>>("consumed_by")?.map(PrincipalId),
        created_at_ms: r.get("created_at_ms")?,
    })
}

fn row_to_device_code(r: &Row<'_>) -> rusqlite::Result<DeviceCodeRecord> {
    let status_s: String = r.get("status")?;
    let scopes_s: String = r.get("scopes_json")?;
    let policy_s: Option<String> = r.get("policy_json")?;
    Ok(DeviceCodeRecord {
        user_code: r.get("user_code")?,
        client_name: r.get("client_name")?,
        scopes: parse_json_vec(&scopes_s)?,
        grant_kind: r.get("grant_kind")?,
        action_hint: r.get("action_hint")?,
        policy_json: parse_optional_json(policy_s)?,
        status: parse_enum(&status_s)?,
        principal_id: r.get::<_, Option<String>>("principal_id")?.map(PrincipalId),
        interval_secs: r.get("interval_secs")?,
        last_polled_at_ms: r.get("last_polled_at_ms")?,
        expires_at_ms: r.get("expires_at_ms")?,
        created_at_ms: r.get("created_at_ms")?,
    })
}

impl IdentityStore for SqliteStorage {
    fn set_principal_server_role(
        &self,
        principal_id: &PrincipalId,
        role: ServerRole,
    ) -> StorageResult<()> {
        let now_ms = clock::now_ms();
        self.inner.pool.write_tx(|tx| {
            let changed = tx
                .execute(
                    "UPDATE principals SET server_role = ?2, updated_at_ms = ?3 WHERE id = ?1",
                    params![principal_id.0, role.as_str(), now_ms],
                )
                .map_err(map_sql_err)?;
            if changed == 0 {
                return Err(StorageError::NotFound(format!(
                    "principal {}",
                    principal_id.0
                )));
            }
            Ok(())
        })
    }

    fn get_principal_server_role(&self, principal_id: &PrincipalId) -> StorageResult<ServerRole> {
        self.inner.pool.read(|conn| {
            let s: String = conn
                .query_row(
                    "SELECT server_role FROM principals WHERE id = ?1",
                    [&principal_id.0],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)?;
            s.parse::<ServerRole>().map_err(StorageError::Backend)
        })
    }

    fn list_principals(&self, active_only: bool) -> StorageResult<Vec<Principal>> {
        self.inner.pool.read(|conn| {
            let sql = if active_only {
                "SELECT * FROM principals WHERE active = 1 ORDER BY created_at_ms ASC"
            } else {
                "SELECT * FROM principals ORDER BY created_at_ms ASC"
            };
            let mut st = conn.prepare(sql).map_err(map_sql_err)?;
            let out = st
                .query_map([], row_to_principal)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn set_principal_active(&self, principal_id: &PrincipalId, active: bool) -> StorageResult<()> {
        let now_ms = clock::now_ms();
        self.inner.pool.write_tx(|tx| {
            let changed = tx
                .execute(
                    "UPDATE principals SET active = ?2, updated_at_ms = ?3 WHERE id = ?1",
                    params![principal_id.0, i64::from(active), now_ms],
                )
                .map_err(map_sql_err)?;
            if changed == 0 {
                return Err(StorageError::NotFound(format!(
                    "principal {}",
                    principal_id.0
                )));
            }
            Ok(())
        })
    }

    fn upsert_membership(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
        role: ProjectRole,
    ) -> StorageResult<ProjectMembership> {
        let now_ms = clock::now_ms();
        let (membership, seq) = self.inner.pool.write_tx(|tx| {
            tx.execute(
                "INSERT INTO project_memberships (project_id, principal_id, role, added_by, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(project_id, principal_id) DO UPDATE SET
                    role = excluded.role,
                    added_by = excluded.added_by",
                params![
                    project_id.0,
                    principal_id.0,
                    role.as_str(),
                    actor.actor_principal_id.0,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                project_id,
                actor,
                "membership.upserted",
                None,
                Some(&principal_id.0),
                &json!({ "principal_id": principal_id.0, "role": role.as_str() }),
                now_ms,
            )?;
            let m = tx
                .query_row(
                    "SELECT * FROM project_memberships WHERE project_id = ?1 AND principal_id = ?2",
                    params![project_id.0, principal_id.0],
                    row_to_membership,
                )
                .map_err(map_sql_err)?;
            Ok((m, seq))
        })?;
        self.inner.hub.notify(project_id, seq);
        Ok(membership)
    }

    fn get_membership(
        &self,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
    ) -> StorageResult<Option<ProjectMembership>> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM project_memberships WHERE project_id = ?1 AND principal_id = ?2",
                params![project_id.0, principal_id.0],
                row_to_membership,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn list_memberships(&self, project_id: &ProjectId) -> StorageResult<Vec<ProjectMembership>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM project_memberships WHERE project_id = ?1 ORDER BY created_at_ms ASC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map([&project_id.0], row_to_membership)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn list_principal_memberships(
        &self,
        principal_id: &PrincipalId,
    ) -> StorageResult<Vec<ProjectMembership>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM project_memberships WHERE principal_id = ?1 ORDER BY created_at_ms ASC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map([&principal_id.0], row_to_membership)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn remove_membership(
        &self,
        actor: &ActorContext,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
    ) -> StorageResult<()> {
        let now_ms = clock::now_ms();
        let seq = self.inner.pool.write_tx(|tx| {
            let deleted = tx
                .execute(
                    "DELETE FROM project_memberships WHERE project_id = ?1 AND principal_id = ?2",
                    params![project_id.0, principal_id.0],
                )
                .map_err(map_sql_err)?;
            if deleted == 0 {
                return Err(StorageError::NotFound("membership not found".into()));
            }
            append_event(
                tx,
                project_id,
                actor,
                "membership.removed",
                None,
                Some(&principal_id.0),
                &json!({ "principal_id": principal_id.0 }),
                now_ms,
            )
        })?;
        self.inner.hub.notify(project_id, seq);
        Ok(())
    }

    fn link_external_identity(
        &self,
        input: LinkExternalIdentityInput,
    ) -> StorageResult<ExternalIdentity> {
        let now_ms = clock::now_ms();
        let id = format!("ext_{}", ulid::Ulid::new());
        self.inner.pool.write_tx(|tx| {
            // If this exact (provider, external_user_id) is already linked:
            // - to the same principal -> update handle/email/verified idempotently
            // - to a different principal -> return Conflict
            if let Some((existing_id, existing_pid)) = tx
                .query_row(
                    "SELECT id, principal_id FROM external_identities
                     WHERE provider = ?1 AND external_user_id = ?2",
                    params![input.provider, input.external_user_id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()
                .map_err(map_sql_err)?
            {
                if existing_pid != input.principal_id.0 {
                    return Err(StorageError::AlreadyExists(format!(
                        "{} identity {} is already linked to another principal",
                        input.provider, input.external_user_id
                    )));
                }
                tx.execute(
                    "UPDATE external_identities
                     SET external_handle = COALESCE(?2, external_handle),
                         email = COALESCE(?3, email),
                         verified = MAX(verified, ?4)
                     WHERE id = ?1",
                    params![
                        existing_id,
                        input.external_handle,
                        input.email,
                        i64::from(input.verified),
                    ],
                )
                .map_err(map_sql_err)?;
                return tx
                    .query_row(
                        "SELECT * FROM external_identities WHERE id = ?1",
                        [&existing_id],
                        row_to_external_identity,
                    )
                    .map_err(map_sql_err);
            }

            tx.execute(
                "INSERT INTO external_identities (
                    id, principal_id, provider, external_user_id, external_handle,
                    email, verified, linked_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    id,
                    input.principal_id.0,
                    input.provider,
                    input.external_user_id,
                    input.external_handle,
                    input.email,
                    i64::from(input.verified),
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            tx.query_row(
                "SELECT * FROM external_identities WHERE id = ?1",
                [&id],
                row_to_external_identity,
            )
            .map_err(map_sql_err)
        })
    }

    fn find_principal_by_external(
        &self,
        provider: &str,
        external_user_id: &str,
    ) -> StorageResult<Option<Principal>> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT p.* FROM principals p
                 JOIN external_identities e ON e.principal_id = p.id
                 WHERE e.provider = ?1 AND e.external_user_id = ?2",
                params![provider, external_user_id],
                row_to_principal,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn list_external_identities(
        &self,
        principal_id: &PrincipalId,
    ) -> StorageResult<Vec<ExternalIdentity>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM external_identities WHERE principal_id = ?1 ORDER BY linked_at_ms ASC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map([&principal_id.0], row_to_external_identity)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn unlink_external_identity(
        &self,
        principal_id: &PrincipalId,
        external_identity_id: &str,
    ) -> StorageResult<bool> {
        self.inner.pool.write_tx(|tx| {
            let changed = tx
                .execute(
                    "DELETE FROM external_identities WHERE id = ?1 AND principal_id = ?2",
                    params![external_identity_id, principal_id.0],
                )
                .map_err(map_sql_err)?;
            Ok(changed > 0)
        })
    }

    fn insert_passkey(&self, cred: PasskeyCredential) -> StorageResult<()> {
        self.inner.pool.write_tx(|tx| {
            tx.execute(
                "INSERT INTO passkey_credentials (
                    credential_id, principal_id, name, passkey_json, sign_count,
                    created_at_ms, last_used_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    cred.credential_id,
                    cred.principal_id.0,
                    cred.name,
                    cred.passkey_json,
                    i64::from(cred.sign_count),
                    cred.created_at_ms,
                    cred.last_used_at_ms,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    fn list_passkeys(&self, principal_id: &PrincipalId) -> StorageResult<Vec<PasskeyCredential>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM passkey_credentials WHERE principal_id = ?1 ORDER BY created_at_ms ASC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map([&principal_id.0], row_to_passkey)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn get_passkey(&self, credential_id: &[u8]) -> StorageResult<Option<PasskeyCredential>> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM passkey_credentials WHERE credential_id = ?1",
                [credential_id],
                row_to_passkey,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn update_passkey_sign_count(
        &self,
        credential_id: &[u8],
        sign_count: u32,
        now_ms: i64,
    ) -> StorageResult<()> {
        self.inner.pool.write_tx(|tx| {
            let changed = tx
                .execute(
                    "UPDATE passkey_credentials SET sign_count = ?2, last_used_at_ms = ?3 WHERE credential_id = ?1",
                    params![credential_id, i64::from(sign_count), now_ms],
                )
                .map_err(map_sql_err)?;
            if changed == 0 {
                return Err(StorageError::NotFound("passkey not found".into()));
            }
            Ok(())
        })
    }

    fn delete_passkey(&self, credential_id: &[u8]) -> StorageResult<bool> {
        self.inner.pool.write_tx(|tx| {
            let deleted = tx
                .execute(
                    "DELETE FROM passkey_credentials WHERE credential_id = ?1",
                    [credential_id],
                )
                .map_err(map_sql_err)?;
            Ok(deleted > 0)
        })
    }

    fn create_credential(&self, input: CreateCredentialInput) -> StorageResult<CredentialRecord> {
        let now_ms = clock::now_ms();
        let id = format!("crd_{}", ulid::Ulid::new());
        let scopes_json = to_json_str(&input.scopes)?;
        let policy_json = input
            .policy_json
            .as_ref()
            .map(to_json_str)
            .transpose()?;
        self.inner.pool.write_tx(|tx| {
            tx.execute(
                "INSERT INTO credentials (
                    id, principal_id, owner_principal_id, kind, token_prefix, token_hash,
                    name, scopes_json, project_id, session_id, parent_session_id,
                    parent_credential_id, policy_json,
                    sliding_ttl_secs, idle_expires_at_ms, absolute_expires_at_ms,
                    last_used_at_ms, revoked_at_ms, revoked_by, created_at_ms
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9, ?10, ?11,
                    ?12, ?13,
                    ?14, ?15, ?16,
                    NULL, NULL, NULL, ?17
                 )",
                params![
                    id,
                    input.principal_id.0,
                    input.owner_principal_id.as_ref().map(|p| p.0.as_str()),
                    input.kind.as_str(),
                    input.token_prefix,
                    input.token_hash,
                    input.name,
                    scopes_json,
                    input.project_id.as_ref().map(|p| p.0.as_str()),
                    input.session_id,
                    input.parent_session_id,
                    input.parent_credential_id,
                    policy_json,
                    input.sliding_ttl_secs,
                    input.idle_expires_at_ms,
                    input.absolute_expires_at_ms,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            tx.query_row(
                "SELECT * FROM credentials WHERE id = ?1",
                [&id],
                row_to_credential,
            )
            .map_err(map_sql_err)
        })
    }

    fn get_credential(&self, credential_id: &str) -> StorageResult<Option<CredentialRecord>> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM credentials WHERE id = ?1",
                [credential_id],
                row_to_credential,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn authenticate_token(
        &self,
        token_hash: &[u8],
        now_ms: i64,
    ) -> StorageResult<Option<(CredentialRecord, Principal, ServerRole)>> {
        self.inner.pool.read(|conn| {
            let cred = conn
                .query_row(
                    "SELECT * FROM credentials
                     WHERE token_hash = ?1
                       AND revoked_at_ms IS NULL
                       AND idle_expires_at_ms > ?2
                       AND absolute_expires_at_ms > ?2",
                    params![token_hash, now_ms],
                    row_to_credential,
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some(cred) = cred else {
                return Ok(None);
            };
            let row = conn
                .query_row(
                    "SELECT * FROM principals WHERE id = ?1 AND active = 1",
                    [&cred.principal_id.0],
                    |r| {
                        let p = row_to_principal(r)?;
                        let sr: String = r.get("server_role")?;
                        let role: ServerRole = parse_enum(&sr)?;
                        Ok((p, role))
                    },
                )
                .optional()
                .map_err(map_sql_err)?;
            Ok(row.map(|(p, sr)| (cred, p, sr)))
        })
    }

    fn touch_credential(
        &self,
        credential_id: &str,
        now_ms: i64,
        new_idle_expires_at_ms: i64,
    ) -> StorageResult<()> {
        self.inner.pool.write_tx(|tx| {
            tx.execute(
                "UPDATE credentials
                 SET last_used_at_ms = ?2,
                     idle_expires_at_ms = MIN(absolute_expires_at_ms, ?3)
                 WHERE id = ?1 AND revoked_at_ms IS NULL",
                params![credential_id, now_ms, new_idle_expires_at_ms],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    fn list_credentials(
        &self,
        principal_id: &PrincipalId,
    ) -> StorageResult<Vec<CredentialRecord>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM credentials
                     WHERE principal_id = ?1 OR owner_principal_id = ?1
                     ORDER BY created_at_ms DESC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map([&principal_id.0], row_to_credential)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn revoke_credential(
        &self,
        credential_id: &str,
        revoked_by: &PrincipalId,
        now_ms: i64,
    ) -> StorageResult<Option<CredentialRecord>> {
        self.inner.pool.write_tx(|tx| {
            let changed = tx
                .execute(
                    "UPDATE credentials
                     SET revoked_at_ms = COALESCE(revoked_at_ms, ?2),
                         revoked_by = COALESCE(revoked_by, ?3)
                     WHERE id = ?1",
                    params![credential_id, now_ms, revoked_by.0],
                )
                .map_err(map_sql_err)?;
            if changed == 0 {
                return Ok(None);
            }
            tx.query_row(
                "SELECT * FROM credentials WHERE id = ?1",
                [credential_id],
                row_to_credential,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn revoke_all_principal_credentials(
        &self,
        principal_id: &PrincipalId,
        revoked_by: &PrincipalId,
        now_ms: i64,
    ) -> StorageResult<usize> {
        self.inner.pool.write_tx(|tx| {
            let n = tx
                .execute(
                    "UPDATE credentials
                     SET revoked_at_ms = ?2, revoked_by = ?3
                     WHERE principal_id = ?1 AND revoked_at_ms IS NULL",
                    params![principal_id.0, now_ms, revoked_by.0],
                )
                .map_err(map_sql_err)?;
            Ok(n)
        })
    }

    fn count_active_child_credentials(
        &self,
        parent_credential_id: &str,
        now_ms: i64,
    ) -> StorageResult<u32> {
        self.inner.pool.read(|conn| {
            let n: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM credentials
                     WHERE parent_credential_id = ?1
                       AND revoked_at_ms IS NULL
                       AND idle_expires_at_ms > ?2
                       AND absolute_expires_at_ms > ?2",
                    params![parent_credential_id, now_ms],
                    |r| r.get(0),
                )
                .map_err(map_sql_err)?;
            Ok(n.max(0) as u32)
        })
    }

    fn revoke_child_credentials(
        &self,
        parent_credential_id: &str,
        revoked_by: &PrincipalId,
        now_ms: i64,
    ) -> StorageResult<Vec<String>> {
        self.inner.pool.write_tx(|tx| {
            let mut st = tx
                .prepare(
                    "UPDATE credentials
                     SET revoked_at_ms = ?2, revoked_by = ?3
                     WHERE parent_credential_id = ?1 AND revoked_at_ms IS NULL
                     RETURNING id",
                )
                .map_err(map_sql_err)?;
            let ids = st
                .query_map(params![parent_credential_id, now_ms, revoked_by.0], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(ids)
        })
    }

    fn revoke_project_agent_credentials(
        &self,
        project_id: &ProjectId,
        principal_id: &PrincipalId,
        revoked_by: &PrincipalId,
        now_ms: i64,
    ) -> StorageResult<Vec<String>> {
        self.inner.pool.write_tx(|tx| {
            let mut st = tx
                .prepare(
                    "UPDATE credentials
                     SET revoked_at_ms = ?3, revoked_by = ?4
                     WHERE project_id = ?1
                       AND principal_id = ?2
                       AND kind IN ('agent_session', 'subagent_ro')
                       AND revoked_at_ms IS NULL
                     RETURNING id",
                )
                .map_err(map_sql_err)?;
            let ids = st
                .query_map(
                    params![project_id.0, principal_id.0, now_ms, revoked_by.0],
                    |r| r.get::<_, String>(0),
                )
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(ids)
        })
    }

    fn create_pairing_code(
        &self,
        code_hash: &[u8],
        principal_id: &PrincipalId,
        created_by_cred_id: &str,
        device_name: Option<String>,
        expires_at_ms: i64,
    ) -> StorageResult<()> {
        let now_ms = clock::now_ms();
        self.inner.pool.write_tx(|tx| {
            tx.execute(
                "INSERT INTO pairing_codes (
                    code_hash, principal_id, created_by_cred_id, device_name,
                    expires_at_ms, consumed_at_ms, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6)",
                params![
                    code_hash,
                    principal_id.0,
                    created_by_cred_id,
                    device_name,
                    expires_at_ms,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    fn consume_pairing_code(
        &self,
        code_hash: &[u8],
        now_ms: i64,
    ) -> StorageResult<Option<(PrincipalId, Option<String>)>> {
        self.inner.pool.write_tx(|tx| {
            let row: Option<(String, Option<String>)> = tx
                .query_row(
                    "UPDATE pairing_codes
                     SET consumed_at_ms = ?2
                     WHERE code_hash = ?1 AND consumed_at_ms IS NULL AND expires_at_ms > ?2
                     RETURNING principal_id, device_name",
                    params![code_hash, now_ms],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .map_err(map_sql_err)?;
            Ok(row.map(|(pid, dev)| (PrincipalId(pid), dev)))
        })
    }

    fn create_invite(&self, input: CreateInviteInput) -> StorageResult<InviteRecord> {
        let now_ms = clock::now_ms();
        let id = format!("inv_{}", ulid::Ulid::new());
        self.inner.pool.write_tx(|tx| {
            tx.execute(
                "INSERT INTO invites (
                    id, token_hash, server_role, project_id, project_role,
                    suggested_handle, email_hint, created_by, expires_at_ms,
                    consumed_at_ms, consumed_by, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, NULL, ?10)",
                params![
                    id,
                    input.token_hash,
                    input.server_role.as_str(),
                    input.project_id.as_ref().map(|p| p.0.as_str()),
                    input.project_role.map(|r| r.as_str()),
                    input.suggested_handle,
                    input.email_hint,
                    input.created_by.0,
                    input.expires_at_ms,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            tx.query_row("SELECT * FROM invites WHERE id = ?1", [&id], row_to_invite)
                .map_err(map_sql_err)
        })
    }

    fn get_invite_by_id(&self, invite_id: &str) -> StorageResult<Option<InviteRecord>> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM invites WHERE id = ?1",
                [invite_id],
                row_to_invite,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn get_invite_by_hash(
        &self,
        token_hash: &[u8],
        now_ms: i64,
    ) -> StorageResult<Option<InviteRecord>> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM invites
                 WHERE token_hash = ?1 AND consumed_at_ms IS NULL AND expires_at_ms > ?2",
                params![token_hash, now_ms],
                row_to_invite,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn consume_invite(
        &self,
        invite_id: &str,
        consumed_by: &PrincipalId,
        now_ms: i64,
    ) -> StorageResult<InviteRecord> {
        self.inner.pool.write_tx(|tx| {
            let inv = tx
                .query_row(
                    "UPDATE invites
                     SET consumed_at_ms = ?2, consumed_by = ?3
                     WHERE id = ?1 AND consumed_at_ms IS NULL AND expires_at_ms > ?2
                     RETURNING *",
                    params![invite_id, now_ms, consumed_by.0],
                    row_to_invite,
                )
                .optional()
                .map_err(map_sql_err)?;
            inv.ok_or_else(|| {
                StorageError::Validation("invite already consumed or expired".into())
            })
        })
    }

    fn create_device_code(&self, input: CreateDeviceCodeInput) -> StorageResult<DeviceCodeRecord> {
        let now_ms = clock::now_ms();
        let scopes_json = to_json_str(&input.scopes)?;
        let policy_json = input
            .policy_json
            .as_ref()
            .map(to_json_str)
            .transpose()?;
        let grant_kind = if input.grant_kind.trim().is_empty() {
            "user_device".to_string()
        } else {
            input.grant_kind
        };
        self.inner.pool.write_tx(|tx| {
            tx.execute(
                "INSERT INTO device_codes (
                    device_code_hash, user_code, client_name, scopes_json,
                    grant_kind, action_hint, policy_json, status,
                    principal_id, interval_secs, last_polled_at_ms, expires_at_ms, created_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'pending', NULL, ?8, NULL, ?9, ?10)",
                params![
                    input.device_code_hash,
                    input.user_code,
                    input.client_name,
                    scopes_json,
                    grant_kind,
                    input.action_hint,
                    policy_json,
                    input.interval_secs,
                    input.expires_at_ms,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            tx.query_row(
                "SELECT * FROM device_codes WHERE device_code_hash = ?1",
                [&input.device_code_hash],
                row_to_device_code,
            )
            .map_err(map_sql_err)
        })
    }

    fn get_device_code_by_user_code(
        &self,
        user_code: &str,
    ) -> StorageResult<Option<DeviceCodeRecord>> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM device_codes WHERE user_code = ?1",
                [user_code],
                row_to_device_code,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn update_device_code_policy(
        &self,
        user_code: &str,
        policy_json: Option<serde_json::Value>,
    ) -> StorageResult<()> {
        let serialized = policy_json.as_ref().map(to_json_str).transpose()?;
        self.inner.pool.write_tx(|tx| {
            tx.execute(
                "UPDATE device_codes SET policy_json = ?2 WHERE user_code = ?1 AND status = 'pending'",
                params![user_code, serialized],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    fn decide_device_code(
        &self,
        user_code: &str,
        principal_id: &PrincipalId,
        approve: bool,
        now_ms: i64,
    ) -> StorageResult<Option<DeviceCodeRecord>> {
        let target_status = if approve { "approved" } else { "denied" };
        self.inner.pool.write_tx(|tx| {
            tx.query_row(
                "UPDATE device_codes
                 SET status = ?2, principal_id = ?3
                 WHERE user_code = ?1 AND status = 'pending' AND expires_at_ms > ?4
                 RETURNING *",
                params![user_code, target_status, principal_id.0, now_ms],
                row_to_device_code,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn poll_device_code(
        &self,
        device_code_hash: &[u8],
        now_ms: i64,
    ) -> StorageResult<Option<(DeviceCodeRecord, DeviceCodeStatus)>> {
        self.inner.pool.write_tx(|tx| {
            let rec = tx
                .query_row(
                    "SELECT * FROM device_codes WHERE device_code_hash = ?1",
                    [device_code_hash],
                    row_to_device_code,
                )
                .optional()
                .map_err(map_sql_err)?;
            let Some(mut rec) = rec else {
                return Ok(None);
            };
            let effective = if rec.status == DeviceCodeStatus::Pending && rec.expires_at_ms <= now_ms
            {
                tx.execute(
                    "UPDATE device_codes SET status = 'expired', last_polled_at_ms = ?2 WHERE device_code_hash = ?1",
                    params![device_code_hash, now_ms],
                )
                .map_err(map_sql_err)?;
                rec.status = DeviceCodeStatus::Expired;
                DeviceCodeStatus::Expired
            } else {
                tx.execute(
                    "UPDATE device_codes SET last_polled_at_ms = ?2 WHERE device_code_hash = ?1",
                    params![device_code_hash, now_ms],
                )
                .map_err(map_sql_err)?;
                rec.status
            };
            rec.last_polled_at_ms = Some(now_ms);
            Ok(Some((rec, effective)))
        })
    }

    fn consume_approved_device_code(
        &self,
        device_code_hash: &[u8],
        now_ms: i64,
    ) -> StorageResult<Option<DeviceCodeRecord>> {
        self.inner.pool.write_tx(|tx| {
            tx.query_row(
                "UPDATE device_codes
                 SET status = 'consumed', last_polled_at_ms = ?2
                 WHERE device_code_hash = ?1 AND status = 'approved' AND expires_at_ms > ?2
                 RETURNING *",
                params![device_code_hash, now_ms],
                row_to_device_code,
            )
            .optional()
            .map_err(map_sql_err)
        })
    }

    fn create_oauth_state(
        &self,
        state_hash: &[u8],
        record: OAuthStateRecord,
    ) -> StorageResult<()> {
        self.inner.pool.write_tx(|tx| {
            tx.execute(
                "INSERT INTO oauth_states (
                    state_hash, provider, pkce_verifier, nonce, invite_id,
                    link_principal_id, redirect_to, expires_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    state_hash,
                    record.provider,
                    record.pkce_verifier,
                    record.nonce,
                    record.invite_id,
                    record.link_principal_id.as_ref().map(|p| p.0.as_str()),
                    record.redirect_to,
                    record.expires_at_ms,
                ],
            )
            .map_err(map_sql_err)?;
            Ok(())
        })
    }

    fn consume_oauth_state(
        &self,
        state_hash: &[u8],
        now_ms: i64,
    ) -> StorageResult<Option<OAuthStateRecord>> {
        self.inner.pool.write_tx(|tx| {
            let rec = tx
                .query_row(
                    "DELETE FROM oauth_states
                     WHERE state_hash = ?1 AND expires_at_ms > ?2
                     RETURNING provider, pkce_verifier, nonce, invite_id, link_principal_id, redirect_to, expires_at_ms",
                    params![state_hash, now_ms],
                    |r| {
                        Ok(OAuthStateRecord {
                            provider: r.get(0)?,
                            pkce_verifier: r.get(1)?,
                            nonce: r.get(2)?,
                            invite_id: r.get(3)?,
                            link_principal_id: r.get::<_, Option<String>>(4)?.map(PrincipalId),
                            redirect_to: r.get(5)?,
                            expires_at_ms: r.get(6)?,
                        })
                    },
                )
                .optional()
                .map_err(map_sql_err)?;
            Ok(rec)
        })
    }
}
