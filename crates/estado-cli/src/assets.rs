//! Embedded skill & rule files so `estado install` works from a single binary on any machine.

pub const SKILL_MD: &str = include_str!("../../../skill/estado/SKILL.md");
pub const ALWAYS_ON: &str = include_str!("../../../skill/always-on.md");

/// Relative path inside the skill folder -> content.
pub fn skill_files() -> [(&'static str, &'static str); 1] {
    [("SKILL.md", SKILL_MD)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_md_has_estado_frontmatter_and_core_verbs() {
        assert!(SKILL_MD.starts_with("---\nname: estado\ndescription: "));
        assert!(
            !SKILL_MD.contains("estado-v2"),
            "SKILL.md should use `estado`, not `estado-v2`"
        );
        for verb in [
            "estado install",
            "estado login",
            "estado join",
            "estado next",
            "estado start",
            "estado progress",
            "estado checkpoint",
            "estado done",
            "estado ask",
            "estado stall",
            "estado decide",
            "estado wait",
            "estado leave",
            "estado status",
        ] {
            assert!(SKILL_MD.contains(verb), "missing {verb} in SKILL.md");
        }
    }

    #[test]
    fn always_on_mentions_estado_without_v2_suffix() {
        assert!(ALWAYS_ON.contains("estado"));
        assert!(!ALWAYS_ON.contains("estado-v2"));
    }
}
