//! Mandatory outbound secret redactor and `RedactingConnector<C>` wrapper.
//!
//! Applies:
//! 1. PEM private key block detection (`-----BEGIN ... PRIVATE KEY-----`)
//! 2. Deterministic provider token/key prefixes (`ghp_`, `github_pat_`, `AKIA`, `sk-`, `est_u_`,
//!    `est_a_`, `xox[baprs]-`, `lin_api_`, `Bearer`/`Basic` auth headers)
//! 3. High-risk `password=`/`secret=`/`token=`/`api_key=` assignments
//! 4. Context-aware Shannon entropy scanning (`>= 24` chars, `>= 4.3` bits/char) near secret
//!    keywords, with a strict allowlist that never redacts git SHA-1/SHA-256 digests, UUIDs,
//!    ULIDs (`tsk_...`, `prj_...`), or colon-delimited TLS certificate fingerprints.

use crate::connector::{
    BoxFuture, PullBatch, PushCommentOutcome, PushCommentRequest, PushIssueOutcome,
    PushIssueRequest, SyncConnector,
};
use crate::error::SyncResult;
use crate::store::SyncProvider;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Summary of secret redactions applied to an outbound payload.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RedactionReport {
    pub redacted_count: usize,
    pub rules_triggered: Vec<String>,
}

impl RedactionReport {
    pub fn record(&mut self, rule: &str) {
        self.redacted_count += 1;
        if !self.rules_triggered.iter().any(|r| r == rule) {
            self.rules_triggered.push(rule.to_string());
        }
    }

    pub fn merge(&mut self, other: Self) {
        self.redacted_count += other.redacted_count;
        for rule in other.rules_triggered {
            if !self.rules_triggered.iter().any(|r| r == &rule) {
                self.rules_triggered.push(rule);
            }
        }
    }
}

/// Redact secrets from arbitrary outbound text before sending to an external tracker.
pub fn redact_secrets(input: &str) -> (String, RedactionReport) {
    let mut report = RedactionReport::default();
    let step1 = redact_pem_blocks(input, &mut report);
    let step2 = redact_auth_headers(&step1, &mut report);
    let step3 = redact_known_tokens(&step2, &mut report);
    let step4 = redact_secret_assignments(&step3, &mut report);
    let step5 = redact_high_entropy_near_context(&step4, &mut report);
    if report.redacted_count > 0 {
        tracing::warn!(
            redacted_count = report.redacted_count,
            rules = ?report.rules_triggered,
            "outbound secret redaction triggered"
        );
    }
    (step5, report)
}

/// Compute Shannon entropy in bits per character.
pub fn shannon_entropy(s: &str) -> f64 {
    if s.is_empty() {
        return 0.0;
    }
    let mut counts: HashMap<char, usize> = HashMap::new();
    let mut total = 0usize;
    for ch in s.chars() {
        *counts.entry(ch).or_insert(0) += 1;
        total += 1;
    }
    let len = total as f64;
    let mut entropy = 0.0;
    for &c in counts.values() {
        let p = c as f64 / len;
        entropy -= p * p.log2();
    }
    entropy
}

/// Allowlist preventing false positives on git hashes, SHA-256 digests, UUIDs, ULIDs, and TLS fingerprints.
pub fn is_allowlisted_token(raw: &str) -> bool {
    let tok = raw.trim_matches(|c: char| {
        matches!(
            c,
            '"' | '\'' | '`' | ',' | ';' | '.' | ')' | '(' | '[' | ']'
        )
    });
    if tok.is_empty() || tok.starts_with("[REDACTED") {
        return true;
    }
    // 40-char git SHA-1 or 64-char SHA-256 hex digest
    if (tok.len() == 40 || tok.len() == 64) && tok.bytes().all(|b| b.is_ascii_hexdigit()) {
        return true;
    }
    // Standard UUID: 8-4-4-4-12 hex
    if is_uuid(tok) {
        return true;
    }
    // Estado prefixed ULID (`tsk_...`, `prj_...`, etc.) or bare 26-char Crockford Base32 ULID
    if is_ulid_or_prefixed_id(tok) {
        return true;
    }
    // Colon-delimited TLS certificate fingerprint (e.g., AA:BB:CC:... with >= 8 octets)
    if is_tls_fingerprint(tok) {
        return true;
    }
    // Plain HTTP/HTTPS URLs without userinfo (`@`)
    if (tok.starts_with("https://") || tok.starts_with("http://")) && !tok.contains('@') {
        return true;
    }
    false
}

fn is_uuid(s: &str) -> bool {
    if s.len() != 36 {
        return false;
    }
    let b = s.as_bytes();
    for (i, &ch) in b.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if ch != b'-' {
                return false;
            }
        } else if !ch.is_ascii_hexdigit() {
            return false;
        }
    }
    true
}

fn is_crockford_base32_ulid(s: &str) -> bool {
    if s.len() != 26 {
        return false;
    }
    s.bytes().all(|b| {
        let u = b.to_ascii_uppercase();
        u.is_ascii_digit() || (u.is_ascii_uppercase() && !matches!(u, b'I' | b'L' | b'O' | b'U'))
    })
}

fn is_ulid_or_prefixed_id(s: &str) -> bool {
    if is_crockford_base32_ulid(s) {
        return true;
    }
    if let Some((prefix, rest)) = s.split_once('_') {
        const ESTADO_PREFIXES: &[&str] = &[
            "prj", "prn", "ms", "epc", "tsk", "cap", "qst", "dec", "apr", "rm", "thr", "msg",
            "evt", "con", "lnk", "qrn",
        ];
        if ESTADO_PREFIXES.contains(&prefix) && is_crockford_base32_ulid(rest) {
            return true;
        }
    }
    false
}

fn is_tls_fingerprint(s: &str) -> bool {
    let parts: Vec<&str> = s.split(':').collect();
    if parts.len() < 8 {
        return false;
    }
    parts
        .iter()
        .all(|p| p.len() == 2 && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn redact_pem_blocks(input: &str, report: &mut RedactionReport) -> String {
    let mut out = String::with_capacity(input.len());
    let mut cursor = 0;

    while let Some(rel_begin) = input[cursor..].find("-----BEGIN ") {
        let begin_idx = cursor + rel_begin;
        let after_begin = begin_idx + "-----BEGIN ".len();
        let Some(rel_hdr_end) = input[after_begin..].find("-----") else {
            break;
        };
        let header_label = &input[after_begin..after_begin + rel_hdr_end];
        if !header_label.contains("PRIVATE KEY") {
            out.push_str(&input[cursor..after_begin + rel_hdr_end + 5]);
            cursor = after_begin + rel_hdr_end + 5;
            continue;
        }

        let end_marker = format!("-----END {header_label}-----");
        out.push_str(&input[cursor..begin_idx]);
        if let Some(rel_end) = input[after_begin..].find(&end_marker) {
            let block_end = after_begin + rel_end + end_marker.len();
            out.push_str("[REDACTED:pem_private_key]");
            report.record("pem_private_key");
            cursor = block_end;
        } else {
            // Unterminated PEM private key header — redact to end of input for safety
            out.push_str("[REDACTED:pem_private_key]");
            report.record("pem_private_key");
            cursor = input.len();
            break;
        }
    }

    out.push_str(&input[cursor..]);
    out
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'+' | b'/' | b'=')
}

fn is_word_boundary_before(bytes: &[u8], idx: usize) -> bool {
    if idx == 0 {
        return true;
    }
    let prev = bytes[idx - 1];
    !(prev.is_ascii_alphanumeric() || prev == b'_')
}

fn redact_auth_headers(input: &str, report: &mut RedactionReport) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        let matched = if is_word_boundary_before(bytes, i) {
            if bytes[i..].len() >= 7 && bytes[i..i + 7].eq_ignore_ascii_case(b"bearer ") {
                Some(("Bearer ", 7, "auth_bearer"))
            } else if bytes[i..].len() >= 6 && bytes[i..i + 6].eq_ignore_ascii_case(b"basic ") {
                Some(("Basic ", 6, "auth_basic"))
            } else {
                None
            }
        } else {
            None
        };

        if let Some((_label, prefix_len, rule)) = matched {
            let mut val_start = i + prefix_len;
            while val_start < bytes.len() && bytes[val_start] == b' ' {
                val_start += 1;
            }
            let mut val_end = val_start;
            while val_end < bytes.len() && is_token_char(bytes[val_end]) {
                val_end += 1;
            }
            let val = &input[val_start..val_end];
            if val.len() >= 12 && !val.starts_with("[REDACTED") && !is_allowlisted_token(val) {
                out.push_str(&input[i..val_start]);
                out.push_str("[REDACTED:auth_header]");
                report.record(rule);
                i = val_end;
                continue;
            }
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

struct PrefixRule {
    prefix: &'static str,
    rule_name: &'static str,
    min_body_len: usize,
    exact_upper_alnum_len: Option<usize>,
    allow_dash: bool,
}

const PREFIX_RULES: &[PrefixRule] = &[
    PrefixRule {
        prefix: "github_pat_",
        rule_name: "github_token",
        min_body_len: 16,
        exact_upper_alnum_len: None,
        allow_dash: false,
    },
    PrefixRule {
        prefix: "ghp_",
        rule_name: "github_token",
        min_body_len: 16,
        exact_upper_alnum_len: None,
        allow_dash: false,
    },
    PrefixRule {
        prefix: "gho_",
        rule_name: "github_token",
        min_body_len: 16,
        exact_upper_alnum_len: None,
        allow_dash: false,
    },
    PrefixRule {
        prefix: "ghu_",
        rule_name: "github_token",
        min_body_len: 16,
        exact_upper_alnum_len: None,
        allow_dash: false,
    },
    PrefixRule {
        prefix: "ghs_",
        rule_name: "github_token",
        min_body_len: 16,
        exact_upper_alnum_len: None,
        allow_dash: false,
    },
    PrefixRule {
        prefix: "ghr_",
        rule_name: "github_token",
        min_body_len: 16,
        exact_upper_alnum_len: None,
        allow_dash: false,
    },
    PrefixRule {
        prefix: "AKIA",
        rule_name: "aws_access_key",
        min_body_len: 16,
        exact_upper_alnum_len: Some(16),
        allow_dash: false,
    },
    PrefixRule {
        prefix: "ASIA",
        rule_name: "aws_access_key",
        min_body_len: 16,
        exact_upper_alnum_len: Some(16),
        allow_dash: false,
    },
    PrefixRule {
        prefix: "sk-ant-",
        rule_name: "anthropic_key",
        min_body_len: 16,
        exact_upper_alnum_len: None,
        allow_dash: true,
    },
    PrefixRule {
        prefix: "sk-",
        rule_name: "sk_api_key",
        min_body_len: 16,
        exact_upper_alnum_len: None,
        allow_dash: true,
    },
    PrefixRule {
        prefix: "est_u_",
        rule_name: "estado_user_token",
        min_body_len: 12,
        exact_upper_alnum_len: None,
        allow_dash: true,
    },
    PrefixRule {
        prefix: "est_a_",
        rule_name: "estado_agent_token",
        min_body_len: 12,
        exact_upper_alnum_len: None,
        allow_dash: true,
    },
    PrefixRule {
        prefix: "xoxb-",
        rule_name: "slack_token",
        min_body_len: 12,
        exact_upper_alnum_len: None,
        allow_dash: true,
    },
    PrefixRule {
        prefix: "xoxa-",
        rule_name: "slack_token",
        min_body_len: 12,
        exact_upper_alnum_len: None,
        allow_dash: true,
    },
    PrefixRule {
        prefix: "xoxp-",
        rule_name: "slack_token",
        min_body_len: 12,
        exact_upper_alnum_len: None,
        allow_dash: true,
    },
    PrefixRule {
        prefix: "xoxr-",
        rule_name: "slack_token",
        min_body_len: 12,
        exact_upper_alnum_len: None,
        allow_dash: true,
    },
    PrefixRule {
        prefix: "xoxs-",
        rule_name: "slack_token",
        min_body_len: 12,
        exact_upper_alnum_len: None,
        allow_dash: true,
    },
    PrefixRule {
        prefix: "lin_api_",
        rule_name: "linear_api_key",
        min_body_len: 16,
        exact_upper_alnum_len: None,
        allow_dash: true,
    },
];

fn redact_known_tokens(input: &str, report: &mut RedactionReport) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    'outer: while i < bytes.len() {
        if is_word_boundary_before(bytes, i) {
            for rule in PREFIX_RULES {
                let p = rule.prefix.as_bytes();
                if bytes[i..].starts_with(p) {
                    let body_start = i + p.len();
                    let mut end = body_start;
                    if let Some(exact) = rule.exact_upper_alnum_len {
                        while end < bytes.len()
                            && (bytes[end].is_ascii_uppercase() || bytes[end].is_ascii_digit())
                        {
                            end += 1;
                        }
                        let body_len = end - body_start;
                        let trailing_ok = end == bytes.len()
                            || !(bytes[end].is_ascii_alphanumeric() || bytes[end] == b'_');
                        if body_len == exact && trailing_ok {
                            out.push_str(&format!("[REDACTED:{}]", rule.rule_name));
                            report.record(rule.rule_name);
                            i = end;
                            continue 'outer;
                        }
                    } else {
                        while end < bytes.len()
                            && (bytes[end].is_ascii_alphanumeric()
                                || bytes[end] == b'_'
                                || (rule.allow_dash && bytes[end] == b'-'))
                        {
                            end += 1;
                        }
                        if end - body_start >= rule.min_body_len {
                            out.push_str(&format!("[REDACTED:{}]", rule.rule_name));
                            report.record(rule.rule_name);
                            i = end;
                            continue 'outer;
                        }
                    }
                }
            }
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

const ASSIGNMENT_KEYS: &[&str] = &[
    "password",
    "passwd",
    "client_secret",
    "api_secret",
    "webhook_secret",
    "secret",
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "auth_token",
    "token",
    "private_key",
];

fn is_safe_placeholder(val: &str) -> bool {
    let lower = val.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "true"
            | "false"
            | "null"
            | "none"
            | "empty"
            | "redacted"
            | "changeme"
            | "example"
            | "placeholder"
    ) || lower.starts_with("[redacted")
        || lower.starts_with("${")
        || lower.starts_with("<")
}

fn redact_secret_assignments(input: &str, report: &mut RedactionReport) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    'outer: while i < bytes.len() {
        if is_word_boundary_before(bytes, i) {
            for &key in ASSIGNMENT_KEYS {
                let klen = key.len();
                if bytes[i..].len() > klen
                    && bytes[i..i + klen].eq_ignore_ascii_case(key.as_bytes())
                {
                    let mut j = i + klen;
                    // Optional closing quote on JSON key
                    if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                        j += 1;
                    }
                    while j < bytes.len() && bytes[j] == b' ' {
                        j += 1;
                    }
                    if j >= bytes.len() || !(bytes[j] == b'=' || bytes[j] == b':') {
                        continue;
                    }
                    j += 1;
                    while j < bytes.len() && bytes[j] == b' ' {
                        j += 1;
                    }
                    let quote = if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                        let q = bytes[j];
                        j += 1;
                        Some(q)
                    } else {
                        None
                    };
                    let val_start = j;
                    let mut val_end = val_start;
                    if let Some(q) = quote {
                        while val_end < bytes.len()
                            && bytes[val_end] != q
                            && bytes[val_end] != b'\n'
                            && bytes[val_end] != b'\r'
                        {
                            val_end += 1;
                        }
                    } else {
                        while val_end < bytes.len()
                            && !bytes[val_end].is_ascii_whitespace()
                            && !matches!(
                                bytes[val_end],
                                b',' | b';' | b')' | b']' | b'}' | b'"' | b'\''
                            )
                        {
                            val_end += 1;
                        }
                    }
                    let val = &input[val_start..val_end];
                    if val.len() >= 8 && !is_safe_placeholder(val) && !is_allowlisted_token(val) {
                        out.push_str(&input[i..val_start]);
                        out.push_str("[REDACTED:secret_assignment]");
                        report.record("secret_assignment");
                        i = val_end;
                        continue 'outer;
                    }
                }
            }
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

const CONTEXT_KEYWORDS: &[&str] = &[
    "secret",
    "token",
    "key",
    "auth",
    "password",
    "passwd",
    "credential",
    "bearer",
    "apikey",
    "api_key",
    "private",
];

fn has_secret_context(input: &str, start: usize, end: usize) -> bool {
    let win_start = floor_char_boundary(input, start.saturating_sub(64));
    let win_end = ceil_char_boundary(input, (end + 64).min(input.len()));
    let window = input[win_start..win_end].to_ascii_lowercase();
    CONTEXT_KEYWORDS.iter().any(|kw| window.contains(kw))
}

fn floor_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn ceil_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx < s.len() && !s.is_char_boundary(idx) {
        idx += 1;
    }
    idx
}

fn is_entropy_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'/' | b':' | b'.')
}

fn has_mixed_classes(tok: &str) -> bool {
    let has_lower = tok.bytes().any(|b| b.is_ascii_lowercase());
    let has_upper = tok.bytes().any(|b| b.is_ascii_uppercase());
    let has_digit = tok.bytes().any(|b| b.is_ascii_digit());
    let has_sym = tok
        .bytes()
        .any(|b| matches!(b, b'_' | b'-' | b'+' | b'/' | b'='));
    (has_lower as u8 + has_upper as u8 + has_digit as u8 + has_sym as u8) >= 2
}

fn redact_high_entropy_near_context(input: &str, report: &mut RedactionReport) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;

    while i < bytes.len() {
        if is_entropy_token_char(bytes[i]) {
            let start = i;
            let mut end = i;
            while end < bytes.len() && is_entropy_token_char(bytes[end]) {
                end += 1;
            }
            // Include optional trailing base64 `=` / `==` padding only when not starting a `key=val`
            if end < bytes.len() && bytes[end] == b'=' {
                let mut pad_end = end;
                while pad_end < bytes.len() && bytes[pad_end] == b'=' && pad_end - end < 2 {
                    pad_end += 1;
                }
                if pad_end == bytes.len() || !is_entropy_token_char(bytes[pad_end]) {
                    end = pad_end;
                }
            }
            let tok = &input[start..end];
            if tok.len() >= 24
                && !is_allowlisted_token(tok)
                && has_mixed_classes(tok)
                && shannon_entropy(tok) >= 4.3
                && has_secret_context(input, start, end)
            {
                out.push_str("[REDACTED:high_entropy]");
                report.record("high_entropy_secret");
            } else {
                out.push_str(tok);
            }
            i = end;
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }

    out
}

/// Mandatory outbound connector wrapper that runs [`redact_secrets`] over every
/// outbound title, description/body, label, and comment before delegating to `C`.
pub struct RedactingConnector<C> {
    inner: C,
}

impl<C> RedactingConnector<C> {
    pub fn new(inner: C) -> Self {
        Self { inner }
    }

    pub fn inner(&self) -> &C {
        &self.inner
    }

    pub fn into_inner(self) -> C {
        self.inner
    }
}

impl<C: SyncConnector> SyncConnector for RedactingConnector<C> {
    fn provider(&self) -> SyncProvider {
        self.inner.provider()
    }

    fn push_issue<'a>(
        &'a self,
        mut req: PushIssueRequest,
    ) -> BoxFuture<'a, SyncResult<PushIssueOutcome>> {
        Box::pin(async move {
            let mut report = RedactionReport::default();
            let (title, r1) = redact_secrets(&req.title);
            report.merge(r1);
            let (body, r2) = redact_secrets(&req.body);
            report.merge(r2);
            let mut clean_labels = Vec::with_capacity(req.labels.len());
            for lbl in &req.labels {
                let (clean, r) = redact_secrets(lbl);
                report.merge(r);
                clean_labels.push(clean);
            }
            req.title = title;
            req.body = body;
            req.labels = clean_labels;

            let mut outcome = self.inner.push_issue(req).await?;
            outcome.redaction.merge(report);
            Ok(outcome)
        })
    }

    fn push_comment<'a>(
        &'a self,
        mut req: PushCommentRequest,
    ) -> BoxFuture<'a, SyncResult<PushCommentOutcome>> {
        Box::pin(async move {
            let (body, report) = redact_secrets(&req.body);
            req.body = body;

            let mut outcome = self.inner.push_comment(req).await?;
            outcome.redaction.merge(report);
            Ok(outcome)
        })
    }

    fn pull_updates<'a>(
        &'a self,
        cursor: Option<&'a str>,
        etag: Option<&'a str>,
    ) -> BoxFuture<'a, SyncResult<PullBatch>> {
        self.inner.pull_updates(cursor, etag)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_provider_tokens_and_pem_keys() {
        let raw = "Token ghp_abcdefghijklmnopqrstuvwxyz123456 and AKIAIOSFODNN7EXAMPLE \
                   and sk-ant-api03-abcdefghijk1234567890 and est_a_0123456789abcdefXYZ \
                   and xoxb-123456789012-abcdef and lin_api_1234567890abcdefXYZ\n\
                   -----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA...\n-----END RSA PRIVATE KEY-----";
        let (clean, report) = redact_secrets(raw);
        assert!(!clean.contains("ghp_"));
        assert!(!clean.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(!clean.contains("sk-ant-"));
        assert!(!clean.contains("est_a_"));
        assert!(!clean.contains("xoxb-"));
        assert!(!clean.contains("lin_api_"));
        assert!(!clean.contains("MIIEpAIBAAKCAQEA"));
        assert!(report.redacted_count >= 7);
    }

    #[test]
    fn allowlist_preserves_git_shas_uuids_ulids_and_tls_fingerprints() {
        let sha1 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4";
        let sha256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        let uuid = "550e8400-e29b-41d4-a716-446655440000";
        let ulid = "tsk_01ARZ3NDEKTSV4RRFFQ69G5FAV";
        let cert_fp = "AA:BB:CC:DD:EE:FF:00:11:22:33:44:55:66:77:88:99:AA:BB:CC:DD";
        let text = format!(
            "secret key commit={sha1} sha256={sha256} uuid={uuid} task={ulid} cert_key={cert_fp}"
        );
        let (clean, report) = redact_secrets(&text);
        assert_eq!(clean, text);
        assert_eq!(report.redacted_count, 0);
    }

    #[test]
    fn redacts_high_entropy_near_context_keyword() {
        let secret_val = "k9X2mP7qR4vW8zB3nL6jF1cH5dT0yG9aE4uS";
        let text = format!("Using custom auth credential {secret_val} in staging");
        let (clean, report) = redact_secrets(&text);
        assert!(!clean.contains(secret_val));
        assert!(clean.contains("[REDACTED:high_entropy]"));
        assert!(
            report
                .rules_triggered
                .iter()
                .any(|r| r == "high_entropy_secret")
        );
    }
}
