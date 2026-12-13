//! Is an agent there to read what the user sends? Listening (an `estado wait` runs for this
//! project: it reads replies and messages within a second), active (a hook ran lately: it
//! reads them with its next prompt), or absent (they wait for the next session).

use std::path::Path;
use std::time::{Duration, SystemTime};

/// How long after a hook ran an agent still counts as active.
pub const ACTIVE_FOR: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presence {
    Listening,
    Active,
    Absent,
}

impl Presence {
    pub fn word(self) -> &'static str {
        match self {
            Presence::Listening => "listening",
            Presence::Active => "active",
            Presence::Absent => "no agent",
        }
    }

    /// How the viewer says it: `agent listening`, `agent active`, `no agent`.
    pub fn label(self) -> &'static str {
        match self {
            Presence::Listening => "agent listening",
            Presence::Active => "agent active",
            Presence::Absent => "no agent",
        }
    }
}

fn active_file(root: &Path) -> std::path::PathBuf {
    root.join(crate::project::DIR).join("active")
}

/// Mark the agent active now. Called by every hook; never fails the hook.
pub fn touch(root: &Path) {
    let _ = std::fs::write(active_file(root), b"");
}

/// The project's presence at `now`.
pub fn of(root: &Path, now: SystemTime) -> Presence {
    let store = crate::store::Store::new(root.to_path_buf());
    if crate::recall::live_waiters(&store) > 0 {
        return Presence::Listening;
    }
    let recent = std::fs::metadata(active_file(root))
        .and_then(|m| m.modified())
        .is_ok_and(|t| now.duration_since(t).map_or(true, |age| age <= ACTIVE_FOR));
    if recent {
        Presence::Active
    } else {
        Presence::Absent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        crate::project::init(d.path()).unwrap();
        d
    }

    #[test]
    fn absent_without_waiter_or_activity() {
        let d = project();
        assert_eq!(of(d.path(), SystemTime::now()), Presence::Absent);
    }

    #[test]
    fn active_within_ten_minutes_of_a_hook() {
        let d = project();
        touch(d.path());
        let now = SystemTime::now();
        assert_eq!(
            of(d.path(), now + Duration::from_secs(9 * 60)),
            Presence::Active
        );
        assert_eq!(
            of(d.path(), now + Duration::from_secs(11 * 60)),
            Presence::Absent
        );
    }

    #[test]
    fn a_stale_registration_is_not_listening() {
        let d = project();
        let wait = d.path().join(".estado/wait");
        std::fs::create_dir_all(&wait).unwrap();
        // A pid that is not an estado process (or not alive), with a made-up start time.
        std::fs::write(wait.join("123"), "999999 1.0").unwrap();
        assert_eq!(of(d.path(), SystemTime::now()), Presence::Absent);
    }
}
