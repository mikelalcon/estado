//! `estado artifact add|list|show|update|approve|delete` CLI verbs (#154).

use crate::session::{
    CliError, CliResult, GlobalOpts, acquire_read_auth, acquire_work_auth, new_idempotency_key,
    resolve_project, run_human_step_up, url_encode_query,
};
use clap::Subcommand;
use estado_core::clock;
use estado_core::domain::{Approval, Artifact, ArtifactKind, ArtifactRevision, ArtifactStatus};
use estado_core::ids::ArtifactCode;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::path::PathBuf;
use std::str::FromStr;

#[derive(Subcommand)]
pub(crate) enum ArtifactCmd {
    /// Publish a new Artifact (`A#`) from `--file` or `--body`.
    Add {
        title: String,
        /// Kind: plan | report | spec | review | verification | diff_summary | attachment.
        #[arg(long, default_value = "report")]
        kind: String,
        /// Initial status: draft | in_review | approved | superseded | archived.
        #[arg(long, default_value = "draft")]
        status: String,
        /// 1-2 line summary for list cards (auto-derived from body if omitted).
        #[arg(long, default_value = "")]
        summary: String,
        /// Inline Markdown content (mutually exclusive with `--file`).
        #[arg(long, conflicts_with = "file")]
        body: Option<String>,
        /// Path to a local Markdown/text file to upload as content.
        #[arg(long, conflicts_with = "body")]
        file: Option<PathBuf>,
        /// Optional MIME type (default `text/markdown`).
        #[arg(long)]
        mime: Option<String>,
        /// Link to a Task (`154` or `154.1`).
        #[arg(long)]
        task: Option<String>,
        /// Link to an Epic (`E13`).
        #[arg(long)]
        epic: Option<String>,
        /// Link to a Milestone (`MS5`).
        #[arg(long)]
        milestone: Option<String>,
        /// Link to a Decision (`D48`).
        #[arg(long)]
        decision: Option<String>,
        /// Link to a Question (`Q78`).
        #[arg(long)]
        question: Option<String>,
        /// Optional repo-relative file path reference.
        #[arg(long)]
        repo_path: Option<String>,
        /// Optional external URL (GitHub/Linear/PR/blob).
        #[arg(long)]
        url: Option<String>,
        /// Optional git commit SHA associated with this artifact.
        #[arg(long)]
        sha: Option<String>,
        /// Mark an earlier artifact (`A#`) as superseded by this new one.
        #[arg(long)]
        supersedes: Option<String>,
        /// Output raw JSON response.
        #[arg(long)]
        json: bool,
    },
    /// List project Artifacts with optional kind/status/task filters.
    List {
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        task: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Show an Artifact (`A1`, `a1`, `1`, or `art_...`).
    Show {
        code: String,
        /// Print only the raw Markdown body (useful for piping).
        #[arg(long)]
        raw: bool,
        /// Include revision history lines.
        #[arg(long)]
        revisions: bool,
        #[arg(long)]
        json: bool,
    },
    /// Update an Artifact (`A#`) content, metadata, or status (creates a new revision).
    Update {
        code: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        summary: Option<String>,
        #[arg(long, conflicts_with = "file")]
        body: Option<String>,
        #[arg(long, conflicts_with = "body")]
        file: Option<PathBuf>,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        repo_path: Option<String>,
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        sha: Option<String>,
        #[arg(long)]
        expected_version: Option<i64>,
        #[arg(long)]
        json: bool,
    },
    /// Approve or request changes on an Artifact (`A#`) via interactive human step-up (`est_u_`).
    Approve {
        code: String,
        /// Verdict: approved | changes_requested | rejected (default: approved).
        #[arg(long, default_value = "approved")]
        verdict: String,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        sha: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Soft-delete an Artifact (`A#`).
    Delete { code: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ArtifactViewDto {
    #[serde(flatten)]
    pub artifact: Artifact,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub created_by_handle: Option<String>,
    #[serde(default)]
    pub updated_by_handle: Option<String>,
    #[serde(default)]
    pub redacted_count: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ArtifactDetailDto {
    #[serde(flatten)]
    pub artifact: Artifact,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub created_by_handle: Option<String>,
    #[serde(default)]
    pub updated_by_handle: Option<String>,
    #[serde(default)]
    pub approvals: Vec<Approval>,
    #[serde(default)]
    pub revisions: Vec<ArtifactRevision>,
}

/// Normalize an artifact reference (`A12`, `a12`, `12`, or `art_...`) for URL path usage.
pub(crate) fn normalize_artifact_ref(raw: &str) -> CliResult<String> {
    let trimmed = raw.trim();
    if trimmed.starts_with("art_") && trimmed.len() > 4 {
        return Ok(trimmed.to_string());
    }
    if let Ok(code) = trimmed.parse::<ArtifactCode>() {
        return Ok(code.to_string());
    }
    if let Ok(num) = trimmed.parse::<u32>()
        && num >= 1
    {
        return Ok(format!("A{num}"));
    }
    Err(CliError::msg(format!(
        "invalid artifact reference {raw:?}: expected A#, a#, bare number, or art_... id"
    )))
}

fn read_content_source(body: Option<String>, file: Option<PathBuf>) -> CliResult<Option<String>> {
    if let Some(path) = file {
        let content = std::fs::read_to_string(&path)
            .map_err(|e| CliError::msg(format!("failed to read {}: {e}", path.display())))?;
        return Ok(Some(content));
    }
    Ok(body)
}

fn format_when(ms: i64) -> String {
    let iso = clock::format_ms(ms);
    match iso.get(..16) {
        Some(prefix) if iso.contains('T') => format!("{} UTC", prefix.replacen('T', " ", 1)),
        _ => iso,
    }
}

pub(crate) fn format_artifact_list(items: &[ArtifactViewDto]) -> Vec<String> {
    if items.is_empty() {
        return vec!["(no artifacts)".into()];
    }
    items
        .iter()
        .map(|item| {
            let a = &item.artifact;
            let code = if item.code.is_empty() {
                a.code()
            } else {
                item.code.clone()
            };
            let by = item
                .created_by_handle
                .as_deref()
                .map(|h| format!(" · @{h}"))
                .unwrap_or_default();
            let link = match (a.entity_kind, a.entity_id.as_deref()) {
                (Some(k), Some(_)) => format!(" · {}", k.as_str()),
                _ => String::new(),
            };
            format!(
                "{code:<4} [{:<12} · {:<10} · v{}] {}{}{}",
                a.kind.as_str(),
                a.status.as_str(),
                a.version,
                a.title,
                link,
                by
            )
        })
        .collect()
}

pub(crate) fn format_artifact_detail(
    d: &ArtifactDetailDto,
    include_revisions: bool,
) -> Vec<String> {
    let a = &d.artifact;
    let code = if d.code.is_empty() {
        a.code()
    } else {
        d.code.clone()
    };
    let mut lines = vec![format!(
        "ARTIFACT {code} [{} · {} · v{}]: {}",
        a.kind.as_str().to_ascii_uppercase(),
        a.status.as_str().to_ascii_uppercase(),
        a.version,
        a.title
    )];
    if !a.summary.trim().is_empty() {
        lines.push(format!("SUMMARY: {}", a.summary));
    }
    if let Some(ref handle) = d.created_by_handle {
        lines.push(format!(
            "AUTHOR: @{handle} · {}",
            format_when(a.created_at_ms)
        ));
    }
    if let Some(ref path) = a.repo_path {
        lines.push(format!("REPO_PATH: {path}"));
    }
    if let Some(ref url) = a.external_url {
        lines.push(format!("URL: {url}"));
    }
    if let Some(ref sha) = a.commit_sha {
        lines.push(format!("SHA: {sha}"));
    }
    if !d.approvals.is_empty() {
        let verdicts: Vec<String> = d
            .approvals
            .iter()
            .map(|ap| {
                let note = ap
                    .note
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(|n| format!(" ({n})"))
                    .unwrap_or_default();
                format!("{}{}", ap.verdict.as_str(), note)
            })
            .collect();
        lines.push(format!("APPROVALS: {}", verdicts.join(", ")));
    }
    if include_revisions && !d.revisions.is_empty() {
        lines.push("REVISIONS:".into());
        for rev in &d.revisions {
            lines.push(format!(
                "  v{} [{}] {} ({})",
                rev.version,
                rev.status.as_str(),
                rev.title,
                format_when(rev.created_at_ms)
            ));
        }
    }
    if !a.content_md.is_empty() {
        lines.push(String::new());
        lines.push(a.content_md.clone());
    }
    lines
}

pub(crate) fn cmd_artifact(opts: &GlobalOpts, sub: ArtifactCmd) -> CliResult<()> {
    match sub {
        ArtifactCmd::Add {
            title,
            kind,
            status,
            summary,
            body,
            file,
            mime,
            task,
            epic,
            milestone,
            decision,
            question,
            repo_path,
            url,
            sha,
            supersedes,
            json: json_out,
        } => {
            let parsed_kind = ArtifactKind::from_str(&kind).map_err(CliError::msg)?;
            let parsed_status = ArtifactStatus::from_str(&status).map_err(CliError::msg)?;
            let content_md = read_content_source(body, file)?.unwrap_or_default();

            let resolved = resolve_project(opts)?;
            let auth = acquire_work_auth(&resolved, opts, "publish artifact")?;
            let (_, val) = resolved.server.client.request_json(
                "POST",
                &format!("/v1/projects/{}/artifacts", resolved.project_id),
                Some(&auth.token),
                Some(&json!({
                    "title": title,
                    "kind": parsed_kind.as_str(),
                    "status": parsed_status.as_str(),
                    "summary": summary,
                    "content_md": content_md,
                    "mime_type": mime,
                    "task_code": task,
                    "epic_code": epic,
                    "milestone_code": milestone,
                    "decision_code": decision,
                    "question_code": question,
                    "repo_path": repo_path,
                    "external_url": url,
                    "commit_sha": sha,
                    "supersedes_artifact_id": supersedes,
                })),
                Some(&new_idempotency_key()),
            )?;

            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&val).map_err(|e| CliError::msg(e.to_string()))?
                );
                return Ok(());
            }
            let view: ArtifactViewDto =
                serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
            let code = if view.code.is_empty() {
                view.artifact.code()
            } else {
                view.code
            };
            let redacted_note = match view.redacted_count {
                Some(n) if n > 0 => format!(" (redacted {n} secret(s))"),
                _ => String::new(),
            };
            println!(
                "{code} [{} · {}] {}{}",
                view.artifact.kind.as_str(),
                view.artifact.status.as_str(),
                view.artifact.title,
                redacted_note
            );
            Ok(())
        }

        ArtifactCmd::List {
            kind,
            status,
            task,
            json: json_out,
        } => {
            if let Some(ref k) = kind {
                ArtifactKind::from_str(k).map_err(CliError::msg)?;
            }
            if let Some(ref s) = status {
                ArtifactStatus::from_str(s).map_err(CliError::msg)?;
            }
            let resolved = resolve_project(opts)?;
            let auth = acquire_read_auth(&resolved, opts)?;
            let mut qs = Vec::new();
            if let Some(k) = kind {
                qs.push(format!("kind={}", url_encode_query(&k)));
            }
            if let Some(s) = status {
                qs.push(format!("status={}", url_encode_query(&s)));
            }
            if let Some(t) = task {
                qs.push(format!("task={}", url_encode_query(&t)));
            }
            let suffix = if qs.is_empty() {
                String::new()
            } else {
                format!("?{}", qs.join("&"))
            };
            let (_, val) = resolved.server.client.request_json(
                "GET",
                &format!("/v1/projects/{}/artifacts{suffix}", resolved.project_id),
                Some(&auth.token),
                None,
                None,
            )?;
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&val).map_err(|e| CliError::msg(e.to_string()))?
                );
                return Ok(());
            }
            let items: Vec<ArtifactViewDto> =
                serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
            for line in format_artifact_list(&items) {
                println!("{line}");
            }
            Ok(())
        }

        ArtifactCmd::Show {
            code,
            raw,
            revisions,
            json: json_out,
        } => {
            let norm = normalize_artifact_ref(&code)?;
            let resolved = resolve_project(opts)?;
            let auth = acquire_read_auth(&resolved, opts)?;
            let (_, val) = resolved.server.client.request_json(
                "GET",
                &format!("/v1/projects/{}/artifacts/{norm}", resolved.project_id),
                Some(&auth.token),
                None,
                None,
            )?;
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&val).map_err(|e| CliError::msg(e.to_string()))?
                );
                return Ok(());
            }
            let detail: ArtifactDetailDto =
                serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
            if raw {
                print!("{}", detail.artifact.content_md);
                if !detail.artifact.content_md.ends_with('\n') {
                    println!();
                }
                return Ok(());
            }
            for line in format_artifact_detail(&detail, revisions) {
                println!("{line}");
            }
            Ok(())
        }

        ArtifactCmd::Update {
            code,
            title,
            summary,
            body,
            file,
            status,
            repo_path,
            url,
            sha,
            expected_version,
            json: json_out,
        } => {
            let norm = normalize_artifact_ref(&code)?;
            let parsed_status = status
                .as_deref()
                .map(ArtifactStatus::from_str)
                .transpose()
                .map_err(CliError::msg)?;
            let content_md = read_content_source(body, file)?;

            let mut payload = serde_json::Map::new();
            if let Some(t) = title {
                payload.insert("title".into(), json!(t));
            }
            if let Some(s) = summary {
                payload.insert("summary".into(), json!(s));
            }
            if let Some(c) = content_md {
                payload.insert("content_md".into(), json!(c));
            }
            if let Some(st) = parsed_status {
                payload.insert("status".into(), json!(st.as_str()));
            }
            if let Some(rp) = repo_path {
                payload.insert("repo_path".into(), json!(rp));
            }
            if let Some(u) = url {
                payload.insert("external_url".into(), json!(u));
            }
            if let Some(s) = sha {
                payload.insert("commit_sha".into(), json!(s));
            }
            if let Some(ev) = expected_version {
                payload.insert("expected_version".into(), json!(ev));
            }
            if payload.is_empty() {
                return Err(CliError::msg(
                    "nothing to update: pass --title, --summary, --body, --file, --status, --repo-path, --url, or --sha",
                ));
            }

            let resolved = resolve_project(opts)?;
            let auth = acquire_work_auth(&resolved, opts, &format!("update artifact {norm}"))?;
            let (_, val) = resolved.server.client.request_json(
                "PATCH",
                &format!("/v1/projects/{}/artifacts/{norm}", resolved.project_id),
                Some(&auth.token),
                Some(&serde_json::Value::Object(payload)),
                Some(&new_idempotency_key()),
            )?;
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&val).map_err(|e| CliError::msg(e.to_string()))?
                );
                return Ok(());
            }
            let view: ArtifactViewDto =
                serde_json::from_value(val).map_err(|e| CliError::msg(e.to_string()))?;
            println!(
                "{} UPDATED [v{} · {}] {}",
                view.artifact.code(),
                view.artifact.version,
                view.artifact.status.as_str(),
                view.artifact.title
            );
            Ok(())
        }

        ArtifactCmd::Approve {
            code,
            verdict,
            note,
            sha,
            json: json_out,
        } => {
            let norm = normalize_artifact_ref(&code)?;
            let resolved = resolve_project(opts)?;
            let human_token = run_human_step_up(
                &resolved.server.client,
                &format!("approve artifact {norm} ({verdict})"),
                false,
            )?;
            let (_, val) = resolved.server.client.request_json(
                "POST",
                &format!(
                    "/v1/projects/{}/artifacts/{norm}/approve",
                    resolved.project_id
                ),
                Some(&human_token),
                Some(&json!({
                    "verdict": verdict,
                    "note": note,
                    "commit_sha": sha,
                })),
                Some(&new_idempotency_key()),
            )?;
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&val).map_err(|e| CliError::msg(e.to_string()))?
                );
                return Ok(());
            }
            let status = val["artifact"]["status"].as_str().unwrap_or("updated");
            println!("{norm} {verdict} (status={status})");
            Ok(())
        }

        ArtifactCmd::Delete { code } => {
            let norm = normalize_artifact_ref(&code)?;
            let resolved = resolve_project(opts)?;
            let auth = acquire_work_auth(&resolved, opts, &format!("delete artifact {norm}"))?;
            let _ = resolved.server.client.request_json(
                "DELETE",
                &format!("/v1/projects/{}/artifacts/{norm}", resolved.project_id),
                Some(&auth.token),
                None,
                Some(&new_idempotency_key()),
            )?;
            println!("{norm} DELETED");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use estado_core::domain::EntityKind;
    use estado_core::ids::{ArtifactId, PrincipalId, ProjectId};

    fn sample_artifact() -> Artifact {
        Artifact {
            id: ArtifactId("art_01TEST".into()),
            project_id: ProjectId("prj_01TEST".into()),
            num: 7,
            kind: ArtifactKind::Plan,
            status: ArtifactStatus::InReview,
            title: "Artifacts Phase 1 Plan".into(),
            summary: "Schema, REST API, and CLI".into(),
            content_md: "# Plan\n\nShip A# artifacts.".into(),
            mime_type: "text/markdown".into(),
            repo_path: Some("docs/artifacts.md".into()),
            external_url: None,
            entity_kind: Some(EntityKind::Task),
            entity_id: Some("tsk_154".into()),
            commit_sha: Some("abc1234".into()),
            version: 2,
            supersedes_artifact_id: None,
            created_by: Some(PrincipalId("prn_1".into())),
            updated_by: Some(PrincipalId("prn_1".into())),
            created_at_ms: 1_760_000_000_000,
            updated_at_ms: 1_760_000_000_000,
            deleted_at_ms: None,
        }
    }

    #[test]
    fn normalizes_artifact_codes_and_ids() {
        assert_eq!(normalize_artifact_ref("A12").unwrap(), "A12");
        assert_eq!(normalize_artifact_ref("a12").unwrap(), "A12");
        assert_eq!(normalize_artifact_ref("12").unwrap(), "A12");
        assert_eq!(normalize_artifact_ref("art_01ABC").unwrap(), "art_01ABC");
        assert!(normalize_artifact_ref("A0").is_err());
        assert!(normalize_artifact_ref("Q12").is_err());
        assert!(normalize_artifact_ref("").is_err());
    }

    #[test]
    fn formats_artifact_list_and_detail_cleanly() {
        let dto = ArtifactViewDto {
            artifact: sample_artifact(),
            code: "A7".into(),
            created_by_handle: Some("maya/agy-owl".into()),
            updated_by_handle: Some("maya/agy-owl".into()),
            redacted_count: None,
        };
        let list = format_artifact_list(&[dto]);
        assert_eq!(list.len(), 1);
        assert!(list[0].contains("A7"));
        assert!(list[0].contains("plan"));
        assert!(list[0].contains("in_review"));
        assert!(list[0].contains("@maya/agy-owl"));

        let detail = ArtifactDetailDto {
            artifact: sample_artifact(),
            code: "A7".into(),
            created_by_handle: Some("maya/agy-owl".into()),
            updated_by_handle: Some("maya/agy-owl".into()),
            approvals: vec![],
            revisions: vec![ArtifactRevision {
                id: "arv_1".into(),
                artifact_id: ArtifactId("art_01TEST".into()),
                project_id: ProjectId("prj_01TEST".into()),
                version: 2,
                status: ArtifactStatus::InReview,
                title: "Artifacts Phase 1 Plan".into(),
                summary: "Schema, REST API, and CLI".into(),
                content_md: "# Plan\n\nShip A# artifacts.".into(),
                commit_sha: Some("abc1234".into()),
                edited_by: Some(PrincipalId("prn_1".into())),
                created_at_ms: 1_760_000_000_000,
            }],
        };
        let rendered = format_artifact_detail(&detail, true).join("\n");
        assert!(rendered.contains("ARTIFACT A7 [PLAN · IN_REVIEW · v2]: Artifacts Phase 1 Plan"));
        assert!(rendered.contains("AUTHOR: @maya/agy-owl"));
        assert!(rendered.contains("REVISIONS:"));
        assert!(rendered.contains("# Plan"));
    }
}
