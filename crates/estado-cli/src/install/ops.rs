//! Pure text helpers for the installer: marker blocks and hook-command recognition.

pub const BEGIN: &str = "<!-- estado:begin -->";
pub const END: &str = "<!-- estado:end -->";

/// True unless the markers are stray: zero of each, or exactly one BEGIN before one END, is fine.
pub fn markers_balanced(existing: &str) -> bool {
    let (b, e) = (
        existing.matches(BEGIN).count(),
        existing.matches(END).count(),
    );
    match (b, e) {
        (0, 0) => true,
        (1, 1) => existing.find(BEGIN) < existing.find(END),
        _ => false,
    }
}

/// Byte range of an existing block, including the end marker's line break.
fn block_range(existing: &str) -> Option<(usize, usize)> {
    if !markers_balanced(existing) {
        return None;
    }
    let start = existing.find(BEGIN)?;
    let end_marker = start + existing[start..].find(END)?;
    let mut end = end_marker + END.len();
    if existing[end..].starts_with("\r\n") {
        end += 2;
    } else if existing[end..].starts_with('\n') {
        end += 1;
    }
    Some((start, end))
}

/// Wrap `block` in the markers; replace an existing block, else append after one blank line.
pub fn upsert_block(existing: &str, block: &str) -> String {
    if !markers_balanced(existing) {
        return existing.to_string();
    }
    let wrapped = format!("{BEGIN}\n{}\n{END}\n", block.trim_end());
    if let Some((start, end)) = block_range(existing) {
        return format!("{}{}{}", &existing[..start], wrapped, &existing[end..]);
    }
    if existing.is_empty() {
        return wrapped;
    }
    let mut out = existing.to_string();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if !out.ends_with("\n\n") {
        out.push('\n');
    }
    out.push_str(&wrapped);
    out
}

/// Remove the block and the one blank line `upsert_block` put before it.
pub fn remove_block(existing: &str) -> String {
    let Some((start, end)) = block_range(existing) else {
        return existing.to_string();
    };
    let mut before = existing[..start].to_string();
    if before.ends_with("\n\n") {
        before.pop();
    }
    format!("{before}{}", &existing[end..])
}

/// Does this hook command run `estado hook <agent> ...`? Quoted or not, any path ending in `estado`.
pub fn is_estado_hook(cmd: &str) -> bool {
    let mut from = 0;
    while let Some(i) = cmd[from..].find("estado") {
        let at = from + i;
        from = at + "estado".len();
        let ok_before = cmd[..at]
            .chars()
            .next_back()
            .is_none_or(|c| matches!(c, '/' | '"' | ' ' | '\t'));
        if !ok_before {
            continue;
        }
        let rest = cmd[from..].strip_prefix('"').unwrap_or(&cmd[from..]);
        if let Some(rest) = rest.strip_prefix(" hook ") {
            for agent in ["claude", "codex", "antigravity"] {
                if let Some(r) = rest.strip_prefix(agent)
                    && (r.is_empty() || r.starts_with(' '))
                {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsert_appends_then_replaces() {
        let a = upsert_block("# mine", "one\n");
        assert_eq!(a, format!("# mine\n\n{BEGIN}\none\n{END}\n"));
        let b = upsert_block(&a, "two");
        assert_eq!(b, format!("# mine\n\n{BEGIN}\ntwo\n{END}\n"));
        assert_eq!(upsert_block(&b, "two"), b);
        assert_eq!(upsert_block("", "x"), format!("{BEGIN}\nx\n{END}\n"));
    }

    #[test]
    fn remove_restores() {
        let a = upsert_block("# mine", "one");
        assert_eq!(remove_block(&a), "# mine\n");
        let b = format!("top\n\n{}\nafter\n", upsert_block("", "x"));
        assert_eq!(remove_block(&b), "top\n\nafter\n");
        assert_eq!(remove_block("plain\n"), "plain\n");
    }

    #[test]
    fn stray_markers_are_detected_and_left_alone() {
        let only_begin = format!("a\n{BEGIN}\nkeep\n");
        let two = format!("{BEGIN}\nx\n{END}\n{BEGIN}\ny\n{END}\n");
        let reversed = format!("{END}\nz\n{BEGIN}\n");
        for t in [&only_begin, &two, &reversed] {
            assert!(!markers_balanced(t));
            assert_eq!(upsert_block(t, "n"), *t);
            assert_eq!(remove_block(t), *t);
        }
        assert!(markers_balanced("") && markers_balanced("plain"));
    }

    #[test]
    fn hook_recognition() {
        assert!(is_estado_hook("/a/b/estado hook claude stop"));
        assert!(is_estado_hook("\"/a b/estado\" hook codex session-start"));
        assert!(is_estado_hook("estado hook antigravity prompt"));
        assert!(!is_estado_hook("say done"));
        assert!(!is_estado_hook("/x/myestado hook claude stop"));
        assert!(!is_estado_hook("estado hook other stop"));
        assert!(!is_estado_hook("estado status"));
    }
}
