//! Multi-agent identities (`<tool>-<animal>` handles, persisted colors, delivery mode)
//! and deterministic collision-free allocation.

use std::collections::{BTreeMap, BTreeSet};

/// How an agent receives inbox items while idle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryMode {
    /// Keeps a background `estado wait` listener running (~1s push wake: Claude, Antigravity).
    Push,
    /// Turn-driven without idle push wake (Codex: hooks while active, next prompt/standby while idle).
    Pull,
}

impl DeliveryMode {
    pub fn word(self) -> &'static str {
        match self {
            DeliveryMode::Push => "push",
            DeliveryMode::Pull => "pull",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "push" => Some(DeliveryMode::Push),
            "pull" => Some(DeliveryMode::Pull),
            _ => None,
        }
    }

    /// Default delivery mode for a known tool name.
    pub fn default_for_tool(tool: &str) -> Self {
        match tool {
            "claude" | "antigravity" | "agy" => DeliveryMode::Push,
            _ => DeliveryMode::Pull,
        }
    }
}

/// Curated short, punchy animal names for readable handles (`agy-squirrel`, `claude-fox`, ...).
pub const ANIMALS: &[&str] = &[
    "fox", "otter", "owl", "hawk", "wolf", "lynx", "bear", "crow", "seal", "hare", "squirrel",
    "badger", "falcon", "koala", "panda", "gecko", "marten", "raven", "ibis", "puma", "bison",
    "crane", "ferret", "newt",
];

/// Distinct semantic color tokens persisted in `.estado/log` so TUI and remote clients agree.
pub const COLORS: &[&str] = &[
    "sky", "emerald", "amber", "violet", "rose", "cyan", "orange", "lime",
];

/// Short display prefix for a tool name (`antigravity` -> `agy`).
pub fn tool_prefix(tool: &str) -> String {
    match tool.trim().to_ascii_lowercase().as_str() {
        "antigravity" | "agy" => "agy".to_string(),
        "claude" => "claude".to_string(),
        "codex" => "codex".to_string(),
        other => {
            let clean: String = other
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .take(12)
                .collect();
            if clean.is_empty() {
                "agent".to_string()
            } else {
                clean
            }
        }
    }
}

/// Whether `s` is a valid agent handle (lowercase ASCII alphanumerics + `-`/`_`, 1..=32 chars).
pub fn is_valid_handle(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Whether `s` is a valid persisted color token.
pub fn is_valid_color(s: &str) -> bool {
    COLORS.contains(&s)
}

/// Strip an optional leading `@` from a handle mention (`@codex-otter` -> `codex-otter`).
pub fn strip_at(s: &str) -> &str {
    s.strip_prefix('@').unwrap_or(s)
}

fn fnv1a_64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

/// Pick a deterministic, collision-free `<tool>-<animal>` handle and distinct color token.
pub fn allocate_handle_and_color(
    tool: &str,
    session_id: &str,
    used_handles: &BTreeSet<String>,
    used_colors: &BTreeSet<String>,
) -> (String, String) {
    let prefix = tool_prefix(tool);
    let seed = fnv1a_64(&format!("{prefix}:{session_id}"));
    let start_animal = (seed as usize) % ANIMALS.len();
    let mut handle = None;
    for i in 0..ANIMALS.len() {
        let candidate = format!("{prefix}-{}", ANIMALS[(start_animal + i) % ANIMALS.len()]);
        if !used_handles.contains(&candidate) {
            handle = Some(candidate);
            break;
        }
    }
    let handle = handle.unwrap_or_else(|| {
        let base = format!("{prefix}-{}", ANIMALS[start_animal]);
        for n in 2..=999 {
            let candidate = format!("{base}-{n}");
            if !used_handles.contains(&candidate) {
                return candidate;
            }
        }
        format!("{prefix}-agent")
    });

    let start_color = ((seed >> 16) as usize) % COLORS.len();
    let color = (0..COLORS.len())
        .map(|i| COLORS[(start_color + i) % COLORS.len()])
        .find(|c| !used_colors.contains(*c))
        .unwrap_or(COLORS[start_color])
        .to_string();

    (handle, color)
}

/// Resolve a user-supplied agent reference (`@codex-otter`, `codex-otter`, or unambiguous `@codex`)
/// against a roster map. Prefers exact matches, then unambiguous tool/prefix matches among active
/// agents, then among all known agents.
pub fn resolve_handle<'a, T>(
    roster: &'a BTreeMap<String, T>,
    is_active: impl Fn(&T) -> bool,
    tool_of: impl Fn(&T) -> &str,
    query: &str,
) -> Result<&'a str, String> {
    let raw = strip_at(query.trim()).to_ascii_lowercase();
    if raw.is_empty() {
        return Err("empty agent handle".to_string());
    }
    if let Some((k, _)) = roster.get_key_value(&raw) {
        return Ok(k.as_str());
    }
    let normalized = tool_prefix(&raw);
    let active_matches: Vec<&str> = roster
        .iter()
        .filter(|(_, v)| is_active(v))
        .filter(|(k, v)| {
            tool_prefix(tool_of(v)) == normalized
                || k.starts_with(&format!("{raw}-"))
                || k.starts_with(&format!("{normalized}-"))
        })
        .map(|(k, _)| k.as_str())
        .collect();
    if active_matches.len() == 1 {
        return Ok(active_matches[0]);
    }
    if active_matches.len() > 1 {
        return Err(format!(
            "ambiguous agent {query:?} (active matches: {}); use the full handle",
            active_matches.join(", ")
        ));
    }
    let any_matches: Vec<&str> = roster
        .iter()
        .filter(|(k, v)| {
            tool_prefix(tool_of(v)) == normalized
                || k.starts_with(&format!("{raw}-"))
                || k.starts_with(&format!("{normalized}-"))
        })
        .map(|(k, _)| k.as_str())
        .collect();
    if any_matches.len() == 1 {
        return Ok(any_matches[0]);
    }
    if any_matches.len() > 1 {
        return Err(format!(
            "ambiguous agent {query:?} (matches: {}); use the full handle",
            any_matches.join(", ")
        ));
    }
    Err(format!("unknown agent {query:?}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allocate_avoids_handle_and_color_collisions() {
        let mut handles = BTreeSet::new();
        let mut colors = BTreeSet::new();
        for i in 0..8 {
            let (h, c) =
                allocate_handle_and_color("codex", &format!("sess-{i}"), &handles, &colors);
            assert!(h.starts_with("codex-"), "{h}");
            assert!(is_valid_handle(&h), "{h}");
            assert!(is_valid_color(&c), "{c}");
            assert!(handles.insert(h), "duplicate handle");
            assert!(colors.insert(c), "duplicate color within 8 agents");
        }
    }

    #[test]
    fn antigravity_uses_agy_prefix() {
        let (h, _) = allocate_handle_and_color(
            "antigravity",
            "f94424e7",
            &BTreeSet::new(),
            &BTreeSet::new(),
        );
        assert!(h.starts_with("agy-"), "{h}");
    }

    #[test]
    fn resolve_supports_exact_and_unambiguous_tool_shorthand() {
        let mut roster: BTreeMap<String, (&str, bool)> = BTreeMap::new();
        roster.insert("agy-squirrel".into(), ("antigravity", true));
        roster.insert("codex-otter".into(), ("codex", true));
        roster.insert("claude-fox".into(), ("claude", true));
        roster.insert("claude-owl".into(), ("claude", true));

        assert_eq!(
            resolve_handle(&roster, |v| v.1, |v| v.0, "@codex-otter").unwrap(),
            "codex-otter"
        );
        assert_eq!(
            resolve_handle(&roster, |v| v.1, |v| v.0, "@codex").unwrap(),
            "codex-otter"
        );
        assert_eq!(
            resolve_handle(&roster, |v| v.1, |v| v.0, "antigravity").unwrap(),
            "agy-squirrel"
        );
        assert_eq!(
            resolve_handle(&roster, |v| v.1, |v| v.0, "@agy").unwrap(),
            "agy-squirrel"
        );
        let err = resolve_handle(&roster, |v| v.1, |v| v.0, "@claude").unwrap_err();
        assert!(err.contains("ambiguous"), "{err}");
        assert!(
            err.contains("claude-fox") && err.contains("claude-owl"),
            "{err}"
        );
    }
}
