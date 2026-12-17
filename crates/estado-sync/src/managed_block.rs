//! Managed Markdown block splicer, comment marker deduplication, and SHA-256 content hashing.

use aws_lc_rs::digest::{Context, SHA256};

pub const MANAGED_START: &str = "<!-- estado:managed:start -->";
pub const MANAGED_END: &str = "<!-- estado:managed:end -->";
pub const DEFAULT_MANAGED_MAX_BYTES: usize = 8192;
pub const TRUNCATION_SUFFIX: &str = "\n… (truncated)";

const MSG_MARKER_PREFIX: &str = "<!-- estado:msg=";
const MSG_MARKER_SUFFIX: &str = " -->";

/// Truncate `input` cleanly on a UTF-8 character boundary so that the resulting
/// string's byte length is strictly `<= max_bytes`, appending `suffix` when truncated.
pub fn truncate_utf8_with_suffix(input: &str, max_bytes: usize, suffix: &str) -> String {
    if input.len() <= max_bytes {
        return input.to_string();
    }
    if max_bytes <= suffix.len() {
        let mut end = max_bytes;
        while end > 0 && !suffix.is_char_boundary(end) {
            end -= 1;
        }
        return suffix[..end].to_string();
    }
    let budget = max_bytes - suffix.len();
    let mut end = budget.min(input.len());
    while end > 0 && !input.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + suffix.len());
    out.push_str(&input[..end]);
    out.push_str(suffix);
    out
}

/// Build the fenced managed block capped to `max_bytes` total bytes.
pub fn format_managed_block(managed_markdown: &str, max_bytes: usize) -> String {
    let trimmed = managed_markdown.trim();
    // Fenced format: "{MANAGED_START}\n{payload}\n{MANAGED_END}"
    let overhead = MANAGED_START.len() + MANAGED_END.len() + 2;
    let payload_budget = max_bytes.saturating_sub(overhead);
    let payload = truncate_utf8_with_suffix(trimmed, payload_budget, TRUNCATION_SUFFIX);
    format!("{MANAGED_START}\n{payload}\n{MANAGED_END}")
}

/// Splice `managed_markdown` into `existing_body` between `<!-- estado:managed:start -->`
/// and `<!-- estado:managed:end -->`.
///
/// Guarantees:
/// - All human prose outside the markers is preserved **byte-for-byte**.
/// - If markers do not exist, appends a blank line + fenced managed block without altering
///   a single byte of `existing_body`.
/// - The fenced managed block never exceeds `max_bytes` (default [`DEFAULT_MANAGED_MAX_BYTES`] = 8 KiB).
pub fn splice_managed_block(
    existing_body: &str,
    managed_markdown: &str,
    max_bytes: usize,
) -> String {
    let fenced = format_managed_block(managed_markdown, max_bytes);

    if let Some(start_idx) = existing_body.find(MANAGED_START) {
        let search_after = start_idx + MANAGED_START.len();
        if let Some(rel_end) = existing_body[search_after..].find(MANAGED_END) {
            let end_exclusive = search_after + rel_end + MANAGED_END.len();
            let before = &existing_body[..start_idx];
            let after = &existing_body[end_exclusive..];
            let mut out = String::with_capacity(before.len() + fenced.len() + after.len());
            out.push_str(before);
            out.push_str(&fenced);
            out.push_str(after);
            return out;
        }
    }

    if existing_body.is_empty() {
        return fenced;
    }

    let sep = if existing_body.ends_with("\n\n") {
        ""
    } else if existing_body.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };

    let mut out = String::with_capacity(existing_body.len() + sep.len() + fenced.len());
    out.push_str(existing_body);
    out.push_str(sep);
    out.push_str(&fenced);
    out
}

/// Extract human prose from an external issue body by removing the Estado managed block
/// (if present), leaving human-authored content intact.
pub fn strip_managed_block(body: &str) -> String {
    if let Some(start_idx) = body.find(MANAGED_START) {
        let search_after = start_idx + MANAGED_START.len();
        if let Some(rel_end) = body[search_after..].find(MANAGED_END) {
            let end_exclusive = search_after + rel_end + MANAGED_END.len();
            let before = body[..start_idx].trim_end_matches('\n');
            let after = body[end_exclusive..].trim_start_matches('\n');
            return match (before.is_empty(), after.is_empty()) {
                (true, true) => String::new(),
                (false, true) => before.to_string(),
                (true, false) => after.to_string(),
                (false, false) => format!("{before}\n\n{after}"),
            };
        }
    }
    body.to_string()
}

/// Format an outbound comment with a deterministic hidden HTML marker for loop-free deduplication.
pub fn format_comment_with_marker(message_id: &str, author_handle: &str, body: &str) -> String {
    let handle = author_handle.trim_start_matches('@');
    format!(
        "**@{handle}**\n\n{}\n\n{MSG_MARKER_PREFIX}{message_id}{MSG_MARKER_SUFFIX}",
        body.trim_end()
    )
}

/// Extract the Estado `message_id` embedded in an external comment via `<!-- estado:msg=... -->`.
pub fn extract_estado_message_id(comment_body: &str) -> Option<String> {
    let start = comment_body.find(MSG_MARKER_PREFIX)? + MSG_MARKER_PREFIX.len();
    let rest = &comment_body[start..];
    let end = rest.find(MSG_MARKER_SUFFIX)?;
    let id = rest[..end].trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

/// Deterministic SHA-256 hex digest over length-prefixed string parts for idempotent change detection.
pub fn content_hash(parts: &[&str]) -> String {
    let mut ctx = Context::new(&SHA256);
    for part in parts {
        let len_bytes = (part.len() as u64).to_le_bytes();
        ctx.update(&len_bytes);
        ctx.update(part.as_bytes());
    }
    let digest = ctx.finish();
    let mut hex = String::with_capacity(digest.as_ref().len() * 2);
    for b in digest.as_ref() {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splice_preserves_surrounding_human_prose_byte_for_byte() {
        let before = "Intro paragraph with trailing spaces   \r\n\n";
        let after = "\n\nFooter notes — untouched!\t\n";
        let existing = format!("{before}{MANAGED_START}\nold state\n{MANAGED_END}{after}");
        let spliced = splice_managed_block(&existing, "new state", DEFAULT_MANAGED_MAX_BYTES);
        assert!(spliced.starts_with(before));
        assert!(spliced.ends_with(after));
        assert!(spliced.contains("new state"));
        assert!(!spliced.contains("old state"));
    }

    #[test]
    fn splice_appends_cleanly_and_is_idempotent() {
        let human = "Human spec line 1\nLine 2";
        let first = splice_managed_block(human, "Status: in_progress", DEFAULT_MANAGED_MAX_BYTES);
        assert!(first.starts_with(human));
        let second = splice_managed_block(&first, "Status: in_progress", DEFAULT_MANAGED_MAX_BYTES);
        assert_eq!(first, second);
    }

    #[test]
    fn splice_enforces_max_bytes_cap() {
        let huge = "x".repeat(20_000);
        let spliced = splice_managed_block("", &huge, DEFAULT_MANAGED_MAX_BYTES);
        assert!(spliced.len() <= DEFAULT_MANAGED_MAX_BYTES);
        assert!(spliced.contains("… (truncated)"));
    }

    #[test]
    fn comment_marker_roundtrip_and_content_hash() {
        let formatted = format_comment_with_marker("msg_01ABC", "@maya", "Looks good!");
        assert_eq!(
            extract_estado_message_id(&formatted).as_deref(),
            Some("msg_01ABC")
        );
        assert_eq!(extract_estado_message_id("ordinary external comment"), None);

        // Length-prefixing prevents boundary ambiguity collisions
        assert_ne!(content_hash(&["ab", "c"]), content_hash(&["a", "bc"]));
        assert_eq!(content_hash(&["a", "b"]).len(), 64);
    }
}
