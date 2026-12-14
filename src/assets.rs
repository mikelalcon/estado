//! The skill files, embedded so `estado install` works from the single binary.

pub const SKILL_MD: &str = include_str!("../skill/estado/SKILL.md");
pub const FORMAT_MD: &str = include_str!("../skill/estado/references/format.md");
pub const ALWAYS_ON: &str = include_str!("../skill/always-on.md");

/// Relative path inside the skill folder -> content.
pub fn skill_files() -> [(&'static str, &'static str); 2] {
    [("SKILL.md", SKILL_MD), ("references/format.md", FORMAT_MD)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::EVENT_NAMES;

    #[test]
    fn format_md_lists_every_event() {
        for n in EVENT_NAMES {
            assert!(FORMAT_MD.contains(n), "{n}");
        }
    }

    #[test]
    fn skill_md_frontmatter_and_verbs() {
        assert!(SKILL_MD.starts_with("---\nname: estado\ndescription: "));
        for v in [
            "estado init",
            "estado add",
            "estado start",
            "estado progress",
            "estado stall",
            "estado resume",
            "estado done",
            "estado fail",
            "estado cancel",
            "estado ask",
            "estado answer",
            "estado retire",
            "estado decide",
            "estado committed",
            "estado no-commit",
            "estado pushed",
            "estado pr",
            "estado clean",
            "estado status",
            "estado import",
            "estado describe",
            "estado context",
            "estado detail",
            "estado about",
            "estado name",
            "estado priority",
            "estado wait",
        ] {
            assert!(SKILL_MD.contains(v), "{v}");
        }
        assert!(SKILL_MD.lines().count() < 210);
    }

    #[test]
    fn wait_section_is_limited_to_the_agent_the_hook_names() {
        let at = SKILL_MD
            .find("## Questions the user recalls from the viewer")
            .expect("section");
        let rest = &SKILL_MD[at..];
        let section = &rest[..rest[3..].find("\n## ").map_or(rest.len(), |i| i + 3)];
        assert!(
            section.contains("session-start summary tells you to keep `estado wait` running"),
            "{section}"
        );
        assert!(
            section.contains("Other agents: don't run `estado wait`"),
            "{section}"
        );
        assert!(section.contains("never in subagents"), "{section}");
    }

    #[test]
    fn skill_files_use_names_not_icons() {
        for text in [SKILL_MD, FORMAT_MD, ALWAYS_ON] {
            for g in crate::tui::glyphs::GLYPHS {
                assert!(!text.contains(g), "icon {g}");
            }
        }
        for state in [
            "DEFINED",
            "IN_PROGRESS",
            "STALLED",
            "DONE",
            "FAILED",
            "CANCELLED",
            "OPEN",
            "ANSWERED",
            "RETIRED",
        ] {
            assert!(FORMAT_MD.contains(state), "{state}");
        }
    }
}
