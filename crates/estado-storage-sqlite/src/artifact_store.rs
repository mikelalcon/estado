//! `ArtifactStore` implementation on SQLite WAL + FTS5.

use crate::SqliteStorage;
use crate::helpers::{append_event, parse_enum};
use crate::pool::map_sql_err;
use estado_core::clock;
use estado_core::domain::{
    ActorContext, Artifact, ArtifactRevision, ArtifactStatus, EntityKind,
    MAX_ARTIFACT_CONTENT_BYTES,
};
use estado_core::error::{StorageError, StorageResult};
use estado_core::ids::{ArtifactId, PrincipalId, ProjectId};
use estado_core::storage::{
    ArtifactFilter, ArtifactStore, CreateArtifactInput, UpdateArtifactPatch,
};
use rusqlite::{OptionalExtension, Row, params};
use serde_json::json;
use ulid::Ulid;

fn row_to_artifact(r: &Row<'_>) -> rusqlite::Result<Artifact> {
    let kind_s: String = r.get("kind")?;
    let status_s: String = r.get("status")?;
    let entity_kind_s: Option<String> = r.get("entity_kind")?;
    Ok(Artifact {
        id: ArtifactId(r.get("id")?),
        project_id: ProjectId(r.get("project_id")?),
        num: r.get::<_, i64>("num")? as u32,
        kind: parse_enum(&kind_s)?,
        status: parse_enum(&status_s)?,
        title: r.get("title")?,
        summary: r.get("summary")?,
        content_md: r.get("content_md")?,
        mime_type: r.get("mime_type")?,
        repo_path: r.get("repo_path")?,
        external_url: r.get("external_url")?,
        entity_kind: entity_kind_s
            .as_deref()
            .map(parse_enum::<EntityKind>)
            .transpose()?,
        entity_id: r.get("entity_id")?,
        commit_sha: r.get("commit_sha")?,
        version: r.get("version")?,
        supersedes_artifact_id: r
            .get::<_, Option<String>>("supersedes_artifact_id")?
            .map(ArtifactId),
        created_by: r.get::<_, Option<String>>("created_by")?.map(PrincipalId),
        updated_by: r.get::<_, Option<String>>("updated_by")?.map(PrincipalId),
        created_at_ms: r.get("created_at_ms")?,
        updated_at_ms: r.get("updated_at_ms")?,
        deleted_at_ms: r.get("deleted_at_ms")?,
    })
}

fn row_to_revision(r: &Row<'_>) -> rusqlite::Result<ArtifactRevision> {
    let status_s: String = r.get("status")?;
    Ok(ArtifactRevision {
        id: r.get("id")?,
        artifact_id: ArtifactId(r.get("artifact_id")?),
        project_id: ProjectId(r.get("project_id")?),
        version: r.get("version")?,
        status: parse_enum(&status_s)?,
        title: r.get("title")?,
        summary: r.get("summary")?,
        content_md: r.get("content_md")?,
        commit_sha: r.get("commit_sha")?,
        edited_by: r.get::<_, Option<String>>("edited_by")?.map(PrincipalId),
        created_at_ms: r.get("created_at_ms")?,
    })
}

fn validate_title_and_content(title: &str, content_md: &str) -> StorageResult<()> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err(StorageError::Validation(
            "artifact title cannot be empty".into(),
        ));
    }
    if trimmed.chars().count() > 200 {
        return Err(StorageError::Validation(
            "artifact title exceeds 200 characters".into(),
        ));
    }
    if content_md.len() > MAX_ARTIFACT_CONTENT_BYTES {
        return Err(StorageError::Validation(format!(
            "artifact content exceeds {} bytes limit",
            MAX_ARTIFACT_CONTENT_BYTES
        )));
    }
    Ok(())
}

fn insert_revision_snapshot(
    tx: &rusqlite::Transaction<'_>,
    art: &Artifact,
    actor: &ActorContext,
    now_ms: i64,
) -> StorageResult<()> {
    let rev_id = format!("arv_{}", Ulid::new());
    tx.execute(
        "INSERT INTO artifact_revisions (
            id, artifact_id, project_id, version, status,
            title, summary, content_md, commit_sha, edited_by, created_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            rev_id,
            art.id.0,
            art.project_id.0,
            art.version,
            art.status.as_str(),
            art.title,
            art.summary,
            art.content_md,
            art.commit_sha,
            actor.actor_principal_id.0,
            now_ms,
        ],
    )
    .map_err(map_sql_err)?;
    Ok(())
}

impl ArtifactStore for SqliteStorage {
    fn create_artifact(
        &self,
        actor: &ActorContext,
        input: CreateArtifactInput,
    ) -> StorageResult<Artifact> {
        validate_title_and_content(&input.title, &input.content_md)?;
        if input.entity_kind.is_some() != input.entity_id.is_some() {
            return Err(StorageError::Validation(
                "entity_kind and entity_id must both be set or both be null".into(),
            ));
        }

        let now_ms = clock::now_ms();
        let id = ArtifactId::new();
        let title = input.title.trim().to_string();
        let summary = input.summary.trim().to_string();
        let mime_type = if input.mime_type.trim().is_empty() {
            "text/markdown".to_string()
        } else {
            input.mime_type.trim().to_string()
        };

        let (art, seq) = self.inner.pool.write_tx(|tx| {
            let num: u32 = tx
                .query_row(
                    "SELECT COALESCE(MAX(num), 0) + 1 FROM artifacts WHERE project_id = ?1",
                    [&input.project_id.0],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(map_sql_err)? as u32;

            if let Some(ref sup_id) = input.supersedes_artifact_id {
                let exists: Option<String> = tx
                    .query_row(
                        "SELECT project_id FROM artifacts WHERE id = ?1 AND deleted_at_ms IS NULL",
                        [&sup_id.0],
                        |r| r.get(0),
                    )
                    .optional()
                    .map_err(map_sql_err)?;
                match exists {
                    None => {
                        return Err(StorageError::NotFound(format!(
                            "superseded artifact {} not found",
                            sup_id.0
                        )));
                    }
                    Some(pid) if pid != input.project_id.0 => {
                        return Err(StorageError::Validation(
                            "cannot supersede an artifact from a different project".into(),
                        ));
                    }
                    Some(_) => {}
                }
            }

            tx.execute(
                "INSERT INTO artifacts (
                    id, project_id, num, kind, status, title, summary, content_md,
                    mime_type, repo_path, external_url, entity_kind, entity_id,
                    commit_sha, version, supersedes_artifact_id,
                    created_by, updated_by, created_at_ms, updated_at_ms, deleted_at_ms
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                    ?9, ?10, ?11, ?12, ?13,
                    ?14, 1, ?15,
                    ?16, ?16, ?17, ?17, NULL
                 )",
                params![
                    id.0,
                    input.project_id.0,
                    num as i64,
                    input.kind.as_str(),
                    input.status.as_str(),
                    title,
                    summary,
                    input.content_md,
                    mime_type,
                    input.repo_path,
                    input.external_url,
                    input.entity_kind.map(|k| k.as_str()),
                    input.entity_id,
                    input.commit_sha,
                    input.supersedes_artifact_id.as_ref().map(|a| a.0.as_str()),
                    actor.actor_principal_id.0,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;

            if let Some(ref sup_id) = input.supersedes_artifact_id {
                tx.execute(
                    "UPDATE artifacts SET status = 'superseded', updated_by = ?2, updated_at_ms = ?3 WHERE id = ?1",
                    params![sup_id.0, actor.actor_principal_id.0, now_ms],
                )
                .map_err(map_sql_err)?;
            }

            let art = tx
                .query_row("SELECT * FROM artifacts WHERE id = ?1", [&id.0], row_to_artifact)
                .map_err(map_sql_err)?;
            insert_revision_snapshot(tx, &art, actor, now_ms)?;

            let seq = append_event(
                tx,
                &input.project_id,
                actor,
                "artifact.created",
                Some("artifact"),
                Some(&id.0),
                &json!({
                    "num": art.num,
                    "code": art.code(),
                    "kind": art.kind.as_str(),
                    "status": art.status.as_str(),
                    "title": art.title,
                    "entity_kind": art.entity_kind.map(|k| k.as_str()),
                    "entity_id": art.entity_id,
                }),
                now_ms,
            )?;
            Ok((art, seq))
        })?;
        self.inner.hub.notify(&art.project_id, seq);
        Ok(art)
    }

    fn get_artifact(&self, id: &ArtifactId) -> StorageResult<Artifact> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM artifacts WHERE id = ?1 AND deleted_at_ms IS NULL",
                [&id.0],
                row_to_artifact,
            )
            .map_err(map_sql_err)
        })
    }

    fn get_artifact_by_num(&self, project_id: &ProjectId, num: u32) -> StorageResult<Artifact> {
        self.inner.pool.read(|conn| {
            conn.query_row(
                "SELECT * FROM artifacts WHERE project_id = ?1 AND num = ?2 AND deleted_at_ms IS NULL",
                params![project_id.0, num as i64],
                row_to_artifact,
            )
            .map_err(map_sql_err)
        })
    }

    fn list_artifacts(
        &self,
        project_id: &ProjectId,
        filter: &ArtifactFilter,
    ) -> StorageResult<Vec<Artifact>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM artifacts
                     WHERE project_id = ?1
                       AND (?2 = 1 OR deleted_at_ms IS NULL)
                       AND (?3 IS NULL OR kind = ?3)
                       AND (?4 IS NULL OR status = ?4)
                       AND (?5 IS NULL OR entity_kind = ?5)
                       AND (?6 IS NULL OR entity_id = ?6)
                     ORDER BY num DESC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map(
                    params![
                        project_id.0,
                        i64::from(filter.include_deleted),
                        filter.kind.map(|k| k.as_str()),
                        filter.status.map(|s| s.as_str()),
                        filter.entity_kind.map(|k| k.as_str()),
                        filter.entity_id.as_deref(),
                    ],
                    row_to_artifact,
                )
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }

    fn update_artifact(
        &self,
        actor: &ActorContext,
        id: &ArtifactId,
        patch: UpdateArtifactPatch,
        expected_version: Option<i64>,
    ) -> StorageResult<Artifact> {
        let now_ms = clock::now_ms();
        let (art, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row(
                    "SELECT * FROM artifacts WHERE id = ?1 AND deleted_at_ms IS NULL",
                    [&id.0],
                    row_to_artifact,
                )
                .map_err(map_sql_err)?;

            if let Some(exp) = expected_version
                && cur.version != exp
            {
                return Err(StorageError::VersionConflict {
                    expected: exp,
                    actual: cur.version,
                });
            }

            let title = patch
                .title
                .map(|t| t.trim().to_string())
                .unwrap_or_else(|| cur.title.clone());
            let summary = patch
                .summary
                .map(|s| s.trim().to_string())
                .unwrap_or_else(|| cur.summary.clone());
            let content_md = patch.content_md.unwrap_or_else(|| cur.content_md.clone());
            let mime_type = patch
                .mime_type
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| cur.mime_type.clone());
            let status = patch.status.unwrap_or(cur.status);
            let repo_path = patch.repo_path.unwrap_or_else(|| cur.repo_path.clone());
            let external_url = patch
                .external_url
                .unwrap_or_else(|| cur.external_url.clone());
            let commit_sha = patch.commit_sha.unwrap_or_else(|| cur.commit_sha.clone());

            validate_title_and_content(&title, &content_md)?;

            let next_version = cur.version + 1;
            tx.execute(
                "UPDATE artifacts
                 SET title = ?2, summary = ?3, content_md = ?4, mime_type = ?5,
                     status = ?6, repo_path = ?7, external_url = ?8, commit_sha = ?9,
                     version = ?10, updated_by = ?11, updated_at_ms = ?12
                 WHERE id = ?1",
                params![
                    id.0,
                    title,
                    summary,
                    content_md,
                    mime_type,
                    status.as_str(),
                    repo_path,
                    external_url,
                    commit_sha,
                    next_version,
                    actor.actor_principal_id.0,
                    now_ms,
                ],
            )
            .map_err(map_sql_err)?;

            let art = tx
                .query_row(
                    "SELECT * FROM artifacts WHERE id = ?1",
                    [&id.0],
                    row_to_artifact,
                )
                .map_err(map_sql_err)?;
            insert_revision_snapshot(tx, &art, actor, now_ms)?;

            let seq = append_event(
                tx,
                &art.project_id,
                actor,
                "artifact.updated",
                Some("artifact"),
                Some(&art.id.0),
                &json!({
                    "num": art.num,
                    "code": art.code(),
                    "version": art.version,
                    "status": art.status.as_str(),
                    "title": art.title,
                }),
                now_ms,
            )?;
            Ok((art, seq))
        })?;
        self.inner.hub.notify(&art.project_id, seq);
        Ok(art)
    }

    fn delete_artifact(&self, actor: &ActorContext, id: &ArtifactId) -> StorageResult<()> {
        let now_ms = clock::now_ms();
        let (project_id, seq) = self.inner.pool.write_tx(|tx| {
            let cur = tx
                .query_row(
                    "SELECT * FROM artifacts WHERE id = ?1 AND deleted_at_ms IS NULL",
                    [&id.0],
                    row_to_artifact,
                )
                .map_err(map_sql_err)?;
            tx.execute(
                "UPDATE artifacts SET deleted_at_ms = ?2, status = ?3, updated_by = ?4, updated_at_ms = ?2 WHERE id = ?1",
                params![id.0, now_ms, ArtifactStatus::Archived.as_str(), actor.actor_principal_id.0],
            )
            .map_err(map_sql_err)?;
            let seq = append_event(
                tx,
                &cur.project_id,
                actor,
                "artifact.deleted",
                Some("artifact"),
                Some(&cur.id.0),
                &json!({ "num": cur.num, "code": cur.code(), "title": cur.title }),
                now_ms,
            )?;
            Ok((cur.project_id, seq))
        })?;
        self.inner.hub.notify(&project_id, seq);
        Ok(())
    }

    fn list_artifact_revisions(
        &self,
        artifact_id: &ArtifactId,
    ) -> StorageResult<Vec<ArtifactRevision>> {
        self.inner.pool.read(|conn| {
            let mut st = conn
                .prepare(
                    "SELECT * FROM artifact_revisions
                     WHERE artifact_id = ?1
                     ORDER BY version DESC",
                )
                .map_err(map_sql_err)?;
            let out = st
                .query_map([&artifact_id.0], row_to_revision)
                .map_err(map_sql_err)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(map_sql_err)?;
            Ok(out)
        })
    }
}
