//! `estado question <Q#>`: one question's state, pick, answer and linked decisions (#150).

use crate::session::{CliError, CliResult, GlobalOpts, ResolvedProject, acquire_read_auth};
use estado_client::v2::V2ClientError;
use estado_core::clock;
use estado_core::domain::{Decision, DecisionStatus, Question, QuestionState};
use estado_core::ids::QuestionCode;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// A decision recorded against the question (`estado decide --question Q#`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct LinkedDecision {
    pub id: String,
    pub code: String,
    pub num: u32,
    pub title: String,
    pub status: DecisionStatus,
}

/// Wire shape of `GET /v1/projects/{pid}/questions/{ref}`: the question plus resolved handles
/// and linked decisions. Handles are `None` when built from an older server's list endpoints.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct QuestionDetail {
    #[serde(flatten)]
    pub question: Question,
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub asked_by_handle: Option<String>,
    #[serde(default)]
    pub answered_by_handle: Option<String>,
    #[serde(default)]
    pub current_pick_by_handle: Option<String>,
    #[serde(default)]
    pub decisions: Vec<LinkedDecision>,
}

/// Parse a question reference: `Q74`, `q74` or a bare `74`.
pub(crate) fn parse_question_num(raw: &str) -> CliResult<u32> {
    let trimmed = raw.trim();
    trimmed
        .parse::<QuestionCode>()
        .map(|c| c.0)
        .ok()
        .or_else(|| trimmed.parse::<u32>().ok().filter(|n| *n > 0))
        .ok_or_else(|| {
            CliError::msg(format!(
                "invalid question {raw:?}: expected Q#, q# or a number (e.g. Q74)"
            ))
        })
}

/// `2026-12-18 15:10 UTC` (minute precision keeps the view compact).
fn format_when(ms: i64) -> String {
    let iso = clock::format_ms(ms);
    match iso.get(..16) {
        Some(prefix) if iso.contains('T') => format!("{} UTC", prefix.replacen('T', " ", 1)),
        _ => iso,
    }
}

/// `@handle` when the server resolved it, else the raw principal ID.
fn who(handle: Option<&String>, id: Option<&estado_core::ids::PrincipalId>) -> Option<String> {
    handle
        .map(|h| format!("@{h}"))
        .or_else(|| id.map(|p| p.0.clone()))
}

/// `who · when`, skipping whichever part is unknown.
fn by_at(by: Option<String>, at_ms: Option<i64>) -> String {
    [by, at_ms.map(format_when)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Render the compact, `estado resume`-style view of one question.
pub(crate) fn format_question_detail(d: &QuestionDetail) -> Vec<String> {
    let q = &d.question;
    let state = q.state.as_str().to_ascii_uppercase();
    let mut lines = vec![format!(
        "QUESTION {} [{state} · P{}]: {}",
        q.code(),
        q.priority,
        q.title
    )];
    if !q.why.trim().is_empty() {
        lines.push(format!("WHY: {}", q.why));
    }
    if !q.body.trim().is_empty() {
        lines.push(format!("BODY: {}", q.body));
    }
    if !q.options.is_empty() {
        lines.push(format!("OPTIONS: {}", q.options.join(" | ")));
    }
    lines.push(format!(
        "ASKED: {}",
        by_at(
            who(d.asked_by_handle.as_ref(), q.asked_by.as_ref()),
            Some(q.created_at_ms)
        )
    ));
    if let Some(pick) = &q.current_pick {
        let sure = q
            .current_pick_sure
            .map(|s| format!(" ({s}% sure)"))
            .unwrap_or_default();
        let by = who(
            d.current_pick_by_handle.as_ref(),
            q.current_pick_by.as_ref(),
        )
        .map(|w| format!(" by {w}"))
        .unwrap_or_default();
        lines.push(format!("PICK: {pick:?}{sure}{by}"));
    }
    match q.state {
        QuestionState::Open => {}
        QuestionState::Answered => {
            let answer = q.answer_summary.as_deref().unwrap_or("").trim();
            lines.push(format!(
                "ANSWER: {}",
                if answer.is_empty() { "(none)" } else { answer }
            ));
            lines.push(format!(
                "ANSWERED: {}",
                by_at(
                    who(d.answered_by_handle.as_ref(), q.answered_by.as_ref()),
                    q.resolved_at_ms
                )
            ));
        }
        QuestionState::Retired => {
            let reason = q.retire_reason.as_deref().unwrap_or("retired");
            let at = q
                .resolved_at_ms
                .map(|ms| format!(" · {}", format_when(ms)))
                .unwrap_or_default();
            lines.push(format!("RETIRED: {reason}{at}"));
        }
    }
    for dec in &d.decisions {
        lines.push(format!(
            "DECISION: {} {} [{}]",
            dec.code,
            dec.title,
            dec.status.as_str()
        ));
    }
    lines
}

pub(crate) fn cmd_question(opts: &GlobalOpts, code: &str, json_out: bool) -> CliResult<()> {
    let num = parse_question_num(code)?;
    let resolved = crate::session::resolve_project(opts)?;
    let auth = acquire_read_auth(&resolved, opts)?;
    let detail = fetch_question_detail(&resolved, &auth.token, auth.session_path.as_deref(), num)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&detail).map_err(|e| CliError::msg(e.to_string()))?
        );
    } else {
        for line in format_question_detail(&detail) {
            println!("{line}");
        }
    }
    Ok(())
}

fn not_found(num: u32, resolved: &ResolvedProject) -> CliError {
    CliError::msg(format!(
        "question Q{num} not found in project {}",
        resolved.slug
    ))
}

/// An unknown `/v1/*` route (server predates `GET /questions/{ref}`), as opposed to an
/// unknown question, which the server reports as `not found: question Q#`.
fn is_missing_route(err: &V2ClientError) -> bool {
    matches!(
        err,
        V2ClientError::HttpStatus { status: 404 | 405, message, .. }
            if message.starts_with("route not found") || message.is_empty()
    )
}

fn fetch_question_detail(
    resolved: &ResolvedProject,
    token: &str,
    session_path: Option<&Path>,
    num: u32,
) -> CliResult<QuestionDetail> {
    let path = format!("/v1/projects/{}/questions/Q{num}", resolved.project_id);
    match resolved
        .server
        .client
        .request_json("GET", &path, Some(token), None, None)
    {
        Ok((_, val)) => {
            let mut detail: QuestionDetail = serde_json::from_value(val)
                .map_err(|e| CliError::msg(format!("parse question: {e}")))?;
            detail.code = detail.question.code();
            Ok(detail)
        }
        Err(err) if is_missing_route(&err) => {
            fetch_question_detail_from_lists(resolved, token, session_path, num)
        }
        Err(V2ClientError::HttpStatus { status: 404, .. }) => Err(not_found(num, resolved)),
        Err(err) => Err(crate::handle_auth_err(err, session_path)),
    }
}

/// Fallback for servers without the single-question route: list questions and decisions.
fn fetch_question_detail_from_lists(
    resolved: &ResolvedProject,
    token: &str,
    session_path: Option<&Path>,
    num: u32,
) -> CliResult<QuestionDetail> {
    let question = crate::fetch_questions(resolved, token, None, session_path)?
        .into_iter()
        .find(|q| q.num == num)
        .ok_or_else(|| not_found(num, resolved))?;
    let dec_val = crate::api_request(
        resolved,
        "GET",
        &format!("/v1/projects/{}/decisions", resolved.project_id),
        token,
        None,
        None,
        session_path,
    )?;
    let decisions: Vec<Decision> = serde_json::from_value(dec_val)
        .map_err(|e| CliError::msg(format!("parse decisions: {e}")))?;
    Ok(QuestionDetail {
        code: question.code(),
        asked_by_handle: None,
        answered_by_handle: None,
        current_pick_by_handle: None,
        decisions: decisions
            .into_iter()
            .filter(|d| d.question_id.as_ref() == Some(&question.id))
            .map(|d| LinkedDecision {
                code: d.code(),
                id: d.id.0,
                num: d.num,
                title: d.title,
                status: d.status,
            })
            .collect(),
        question,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use estado_core::ids::{PrincipalId, ProjectId, QuestionId};

    // 2026-12-18T14:02:00Z and 2026-12-18T15:10:00Z.
    const ASKED_MS: i64 = 1_797_602_520_000;
    const RESOLVED_MS: i64 = 1_797_606_600_000;

    fn question(state: QuestionState) -> Question {
        Question {
            id: QuestionId("qst_74".into()),
            project_id: ProjectId("prj_1".into()),
            num: 74,
            task_id: None,
            epic_id: None,
            title: "Ship the parser behind a flag?".into(),
            why: "Release is Friday".into(),
            body: "The parser is done but untested on Windows.".into(),
            options: vec!["Flag".into(), "Wait".into()],
            state,
            priority: 1,
            blocking: false,
            current_pick: Some("Flag".into()),
            current_pick_sure: Some(85),
            current_pick_by: Some(PrincipalId("prn_owl".into())),
            answer_summary: None,
            answered_by: None,
            retire_reason: None,
            asked_by: Some(PrincipalId("prn_owl".into())),
            version: 1,
            created_at_ms: ASKED_MS,
            updated_at_ms: ASKED_MS,
            resolved_at_ms: None,
        }
    }

    fn detail(q: Question) -> QuestionDetail {
        QuestionDetail {
            code: q.code(),
            asked_by_handle: Some("maya/claude-owl".into()),
            answered_by_handle: None,
            current_pick_by_handle: Some("maya/claude-owl".into()),
            decisions: vec![],
            question: q,
        }
    }

    #[test]
    fn parses_q_prefixed_lowercase_and_bare_numbers() {
        for raw in ["Q74", "q74", "74", " Q74 "] {
            assert_eq!(parse_question_num(raw).unwrap(), 74, "{raw:?}");
        }
        for bad in ["", "Q", "Q0", "0", "D4", "abc", "-1", "Q7x", "74.1"] {
            let err = parse_question_num(bad).expect_err(bad);
            assert!(
                err.message.contains("expected Q#"),
                "{bad:?}: {}",
                err.message
            );
        }
    }

    #[test]
    fn formats_open_question_with_pick_and_no_answer() {
        let lines = format_question_detail(&detail(question(QuestionState::Open)));
        assert_eq!(
            lines,
            vec![
                "QUESTION Q74 [OPEN · P1]: Ship the parser behind a flag?",
                "WHY: Release is Friday",
                "BODY: The parser is done but untested on Windows.",
                "OPTIONS: Flag | Wait",
                "ASKED: @maya/claude-owl · 2026-12-18 14:02 UTC",
                "PICK: \"Flag\" (85% sure) by @maya/claude-owl",
            ]
        );
    }

    #[test]
    fn formats_answered_question_with_answer_and_linked_decision() {
        let mut q = question(QuestionState::Answered);
        q.answer_summary = Some("Yes, ship behind --parser-v2.".into());
        q.answered_by = Some(PrincipalId("prn_maya".into()));
        q.resolved_at_ms = Some(RESOLVED_MS);
        let mut d = detail(q);
        d.answered_by_handle = Some("maya".into());
        d.decisions = vec![LinkedDecision {
            id: "dec_1".into(),
            code: "D48".into(),
            num: 48,
            title: "Ship parser v2 behind a flag".into(),
            status: DecisionStatus::Accepted,
        }];
        let lines = format_question_detail(&d);
        assert_eq!(
            lines[0],
            "QUESTION Q74 [ANSWERED · P1]: Ship the parser behind a flag?"
        );
        assert!(lines.contains(&"ANSWER: Yes, ship behind --parser-v2.".to_string()));
        assert!(lines.contains(&"ANSWERED: @maya · 2026-12-18 15:10 UTC".to_string()));
        assert_eq!(
            lines.last().unwrap(),
            "DECISION: D48 Ship parser v2 behind a flag [accepted]"
        );
    }

    #[test]
    fn formats_retired_question_and_falls_back_to_principal_ids() {
        let mut q = question(QuestionState::Retired);
        q.retire_reason = Some("superseded by Q80".into());
        q.resolved_at_ms = Some(RESOLVED_MS);
        q.current_pick = None;
        q.current_pick_sure = None;
        q.why = String::new();
        q.body = String::new();
        q.options = vec![];
        q.priority = 0;
        let mut d = detail(q);
        d.asked_by_handle = None;
        let lines = format_question_detail(&d);
        assert_eq!(
            lines,
            vec![
                "QUESTION Q74 [RETIRED · P0]: Ship the parser behind a flag?",
                "ASKED: prn_owl · 2026-12-18 14:02 UTC",
                "RETIRED: superseded by Q80 · 2026-12-18 15:10 UTC",
            ]
        );
    }

    #[test]
    fn detail_round_trips_the_server_wire_shape() {
        let mut d = detail(question(QuestionState::Open));
        d.decisions.push(LinkedDecision {
            id: "dec_1".into(),
            code: "D1".into(),
            num: 1,
            title: "t".into(),
            status: DecisionStatus::Proposed,
        });
        let wire = serde_json::to_value(&d).unwrap();
        assert_eq!(wire["code"], "Q74");
        assert_eq!(wire["state"], "open");
        assert_eq!(wire["asked_by_handle"], "maya/claude-owl");
        let back: QuestionDetail = serde_json::from_value(wire).unwrap();
        assert_eq!(back, d);
    }

    #[test]
    fn missing_route_is_distinguished_from_unknown_question() {
        let route = V2ClientError::HttpStatus {
            status: 404,
            code: Some("not_found".into()),
            message: "route not found: /v1/projects/p/questions/Q1".into(),
            body: serde_json::Value::Null,
        };
        let unknown = V2ClientError::HttpStatus {
            status: 404,
            code: Some("not_found".into()),
            message: "not found: question Q1".into(),
            body: serde_json::Value::Null,
        };
        assert!(is_missing_route(&route));
        assert!(!is_missing_route(&unknown));
    }
}
