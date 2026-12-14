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

/// True if a live `estado wait` process is currently listening for `handle`.
pub fn listening_for(root: &Path, handle: &str) -> bool {
    let store = crate::store::Store::new(root.to_path_buf());
    crate::recall::has_live_waiter_for(&store, handle)
}

/// True if a live unscoped project-level `estado wait` process is running for `root`.
pub fn has_unscoped_waiter(root: &Path) -> bool {
    let store = crate::store::Store::new(root.to_path_buf());
    crate::recall::has_live_unscoped_waiter(&store)
}

/// True if `agent` is currently backed by a live `estado wait` listener — either a handle-scoped
/// waiter (`<pid>-<handle>`) or, for an active push master, an unscoped project waiter (`<pid>`).
pub fn listening_for_agent(
    root: &Path,
    board: &crate::replay::Board,
    agent: &crate::replay::AgentInfo,
) -> bool {
    if !agent.active {
        return false;
    }
    if listening_for(root, &agent.handle) {
        return true;
    }
    board.master.as_deref() == Some(agent.handle.as_str())
        && agent.mode == crate::agents::DeliveryMode::Push
        && has_unscoped_waiter(root)
}

fn recently_active(root: &Path, now: SystemTime) -> bool {
    std::fs::metadata(active_file(root))
        .and_then(|m| m.modified())
        .is_ok_and(|t| now.duration_since(t).map_or(true, |age| age <= ACTIVE_FOR))
}

/// The project's presence at `now`.
pub fn of(root: &Path, now: SystemTime) -> Presence {
    let store = crate::store::Store::new(root.to_path_buf());
    if crate::recall::live_waiters(&store) > 0 {
        return Presence::Listening;
    }
    if recently_active(root, now) {
        Presence::Active
    } else {
        Presence::Absent
    }
}

/// Master-aware project presence at `now`.
///
/// When agents are registered in `board`, project-wide `Presence::Listening` requires the
/// current active `master` itself to have a live waiter (either handle-scoped `<pid>-<handle>`,
/// or an unscoped `<pid>` waiter when the master is a `push` agent — or when no master is
/// registered yet). A `pull` master without a waiter is never reported as `Listening` solely
/// because a non-master worker has a scoped waiter. When `board.agents` is empty, falls back
/// to `of(root, now)`.
pub fn of_board(root: &Path, board: &crate::replay::Board, now: SystemTime) -> Presence {
    if board.agents.is_empty() {
        return of(root, now);
    }
    if board
        .master_agent()
        .is_some_and(|m| listening_for_agent(root, board, m))
        || (board.master.is_none() && has_unscoped_waiter(root))
    {
        return Presence::Listening;
    }
    if recently_active(root, now) {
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
        assert!(!listening_for(d.path(), "agy-fox"));
    }

    #[test]
    fn of_board_checks_master_liveness_when_agents_exist() {
        let d = project();
        let now = SystemTime::now();
        // Empty roster falls back to `of`.
        let empty_board = crate::replay::Board::new();
        assert_eq!(of_board(d.path(), &empty_board, now), Presence::Absent);
        touch(d.path());
        assert_eq!(of_board(d.path(), &empty_board, now), Presence::Active);

        // Pull master without a waiter stays Active (when recently touched) or Absent, never Listening.
        let log = "\
2026-12-10T10:00:00Z AGENT_JOIN codex-otter codex amber pull s1 \"/p\"
2026-12-10T10:01:00Z AGENT_JOIN claude-fox claude emerald push s2 \"/p\"
";
        let board = crate::replay::replay(&crate::format::parse_all(log));
        assert_eq!(board.master.as_deref(), Some("codex-otter"));
        assert!(!listening_for(d.path(), "codex-otter"));
        assert_eq!(of_board(d.path(), &board, now), Presence::Active);
        assert_eq!(
            of_board(d.path(), &board, now + Duration::from_secs(11 * 60)),
            Presence::Absent
        );

        // All agents left -> master is None -> never Listening.
        let left_log = "\
2026-12-10T10:00:00Z AGENT_JOIN codex-otter codex amber pull s1 \"/p\"
2026-12-10T10:01:00Z AGENT_LEAVE codex-otter \"done\"
";
        let left_board = crate::replay::replay(&crate::format::parse_all(left_log));
        assert!(left_board.master.is_none());
        assert_eq!(
            of_board(d.path(), &left_board, now + Duration::from_secs(11 * 60)),
            Presence::Absent
        );
    }
}
