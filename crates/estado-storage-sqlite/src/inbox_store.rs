//! SQLite implementation of `InboxStore`: calm 3-tier human inboxes & thread-scoped agent inboxes.

use crate::SqliteStorage;
use crate::helpers::{parse_enum, to_json_str};
use crate::pool::map_sql_err;
use estado_core::clock;
use estado_core::error::StorageResult;
use estado_core::identity::{InboxItem, InboxTier};
use estado_core::ids::{MessageId, PrincipalId, ProjectId, ThreadId};
use estado_core::storage::{EnqueueInboxInput, InboxStore};
use rusqlite::{OptionalExtension, Row, params};
use serde_json::Value;

fn row_to_inbox_item(r: &Row<'_>) -> rusqlite::Result<InboxItem> {
    let tier_s: String = r.get("tier")?;
    let ek: Option<String> = r.get("entity_kind")?;
    let payload_s: String = r.get("payload_json")?;
    let payload: Value = serde_json::from_str(&payload_s).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(InboxItem {
        id: r.get("id")?,
        project_id: ProjectId(r.get("project_id")?),
        recipient_principal_id: PrincipalId(r.get("recipient_principal_id")?),
        tier: parse_enum(&tier_s)?,
        kind: r.get("kind")?,
        entity_kind: match ek {
            Some(s) => Some(parse_enum(&s)?),
            None => None,
        },
        entity_id: r.get("entity_id")?,
        thread_id: r.get::<_, Option<String>>("thread_id")?.map(ThreadId),
        message_id: r.get::<_, Option<String>>("message_id")?.map(MessageId),
        payload,
        dedupe_key: r.get("dedupe_key")?,
        created_at_ms: r.get("created_at_ms")?,
        delivered_at_ms: r.get("delivered_at_ms")?,
        read_at_ms: r.get("read_at_ms")?,
        acked_at_ms: r.get("acked_at_ms")?,
    })
}

impl InboxStore for SqliteStorage {
    fn enqueue_inbox_item(&self, input: EnqueueInboxInput) -> StorageResult<Option<InboxItem>> {
        let now_ms = clock::now_ms();
        let id = format!("ibx_{}", ulid::Ulid::new());
        let payload_json = to_json_str(&input.payload)?;
        self.inner.pool.write_tx(|tx| {
            if let Some(dk) = input.dedupe_key.as_deref() {
                let exists: Option<String> = tx
                    .query_row(
                        "SELECT id FROM inbox_items
                         WHERE recipient_principal_id = ?1 AND dedupe_key = ?2 AND acked_at_ms IS NULL",
                        params![input.recipient_principal_id.0, dk],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(map_sql_err)?;
                if exists.is_some() {
                    return Ok(None);
                }
            }
            tx.execute(
                "INSERT INTO inbox_items (
                    id, project_id, recipient_principal_id, tier, kind,
                    entity_kind, entity_id, thread_id, message_id,
                    payload_json, dedupe_key, created_at_ms,
                    delivered_at_ms, read_at_ms, acked_at_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, NULL, NULL, NULL)",
                params![
                    id,
                    input.project_id.0,
                    input.recipient_principal_id.0,
                    input.tier.as_str(),
                    input.kind,
                    input.entity_kind.map(|k| k.as_str()),
                    input.entity_id,
                    input.thread_id.as_ref().map(|t| t.0.as_str()),
                    input.message_id.as_ref().map(|m| m.0.as_str()),
                    payload_json,
                    input.dedupe_key,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;
            let item = tx
                .query_row(
                    "SELECT * FROM inbox_items WHERE id = ?1",
                    [&id],
                    row_to_inbox_item,
                )
                .map_err(map_sql_err)?;
            Ok(Some(item))
        })
    }

    fn list_inbox_items(
        &self,
        recipient_principal_id: &PrincipalId,
        project_id: Option<&ProjectId>,
        tier: Option<InboxTier>,
        include_acked: bool,
        limit: usize,
    ) -> StorageResult<Vec<InboxItem>> {
        self.inner.pool.read(|conn| {
            let mut sql =
                String::from("SELECT * FROM inbox_items WHERE recipient_principal_id = ?1");
            if project_id.is_some() {
                sql.push_str(" AND project_id = ?2");
            }
            if tier.is_some() {
                sql.push_str(" AND tier = ?3");
            }
            if !include_acked {
                sql.push_str(" AND acked_at_ms IS NULL");
            }
            sql.push_str(
                " ORDER BY CASE tier WHEN 'blocking' THEN 0 WHEN 'ready_fyi' THEN 1 ELSE 2 END ASC,
                           created_at_ms DESC
                  LIMIT ?4",
            );
            let mut st = conn.prepare(&sql).map_err(map_sql_err)?;
            let proj_s = project_id.map(|p| p.0.as_str()).unwrap_or("");
            let tier_s = tier.map(|t| t.as_str()).unwrap_or("");
            let out = st
                .query_map(
                    params![
                        recipient_principal_id.0,
                        proj_s,
                        tier_s,
                        limit.max(1) as i64
                    ],
                    row_to_inbox_item,
                )
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn mark_inbox_delivered(&self, item_ids: &[String], now_ms: i64) -> StorageResult<()> {
        if item_ids.is_empty() {
            return Ok(());
        }
        self.inner.pool.write_tx(|tx| {
            let mut st = tx
                .prepare(
                    "UPDATE inbox_items SET delivered_at_ms = COALESCE(delivered_at_ms, ?2) WHERE id = ?1",
                )
                .map_err(map_sql_err)?;
            for id in item_ids {
                st.execute(params![id, now_ms]).map_err(map_sql_err)?;
            }
            Ok(())
        })
    }

    fn ack_inbox_item(
        &self,
        recipient_principal_id: &PrincipalId,
        item_id: &str,
        now_ms: i64,
    ) -> StorageResult<bool> {
        self.inner.pool.write_tx(|tx| {
            let n = tx
                .execute(
                    "UPDATE inbox_items
                     SET read_at_ms = COALESCE(read_at_ms, ?3),
                         acked_at_ms = COALESCE(acked_at_ms, ?3)
                     WHERE id = ?1 AND recipient_principal_id = ?2 AND acked_at_ms IS NULL",
                    params![item_id, recipient_principal_id.0, now_ms],
                )
                .map_err(map_sql_err)?;
            Ok(n > 0)
        })
    }

    fn ack_all_inbox(
        &self,
        recipient_principal_id: &PrincipalId,
        project_id: Option<&ProjectId>,
        tier: Option<InboxTier>,
        now_ms: i64,
    ) -> StorageResult<usize> {
        self.inner.pool.write_tx(|tx| {
            let n = match (project_id, tier) {
                (Some(pid), Some(t)) => tx
                    .execute(
                        "UPDATE inbox_items
                         SET read_at_ms = COALESCE(read_at_ms, ?4), acked_at_ms = ?4
                         WHERE recipient_principal_id = ?1 AND project_id = ?2 AND tier = ?3 AND acked_at_ms IS NULL",
                        params![recipient_principal_id.0, pid.0, t.as_str(), now_ms],
                    )
                    .map_err(map_sql_err)?,
                (Some(pid), None) => tx
                    .execute(
                        "UPDATE inbox_items
                         SET read_at_ms = COALESCE(read_at_ms, ?3), acked_at_ms = ?3
                         WHERE recipient_principal_id = ?1 AND project_id = ?2 AND acked_at_ms IS NULL",
                        params![recipient_principal_id.0, pid.0, now_ms],
                    )
                    .map_err(map_sql_err)?,
                (None, Some(t)) => tx
                    .execute(
                        "UPDATE inbox_items
                         SET read_at_ms = COALESCE(read_at_ms, ?3), acked_at_ms = ?3
                         WHERE recipient_principal_id = ?1 AND tier = ?2 AND acked_at_ms IS NULL",
                        params![recipient_principal_id.0, t.as_str(), now_ms],
                    )
                    .map_err(map_sql_err)?,
                (None, None) => tx
                    .execute(
                        "UPDATE inbox_items
                         SET read_at_ms = COALESCE(read_at_ms, ?2), acked_at_ms = ?2
                         WHERE recipient_principal_id = ?1 AND acked_at_ms IS NULL",
                        params![recipient_principal_id.0, now_ms],
                    )
                    .map_err(map_sql_err)?,
            };
            Ok(n)
        })
    }

    fn cancel_inbox_by_dedupe(
        &self,
        recipient_principal_id: &PrincipalId,
        dedupe_key: &str,
        now_ms: i64,
    ) -> StorageResult<usize> {
        self.inner.pool.write_tx(|tx| {
            let n = tx
                .execute(
                    "UPDATE inbox_items
                     SET acked_at_ms = ?3
                     WHERE recipient_principal_id = ?1 AND dedupe_key = ?2 AND acked_at_ms IS NULL",
                    params![recipient_principal_id.0, dedupe_key, now_ms],
                )
                .map_err(map_sql_err)?;
            Ok(n)
        })
    }
}
