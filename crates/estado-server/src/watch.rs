//! Watching every project once a second (log size and mtime, presence), and waking the
//! event streams when something changed.

use estado_core::presence::Presence;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// How often projects are looked at.
pub const POLL: Duration = Duration::from_secs(1);
/// A comment line on quiet streams, so dead connections are noticed.
pub const PING: Duration = Duration::from_secs(15);

#[derive(Clone, Debug, PartialEq)]
pub struct ProjState {
    pub root: PathBuf,
    pub size: u64,
    pub mtime: Option<SystemTime>,
    pub presence: Presence,
    pub missing: bool,
    /// `view::log_id`: changes when the log is replaced, not when it grows.
    pub log_id: String,
}

impl ProjState {
    fn json(&self, id: &str) -> Value {
        json!({
            "id": id,
            "size": self.size,
            "presence": super::api::presence_word(self.presence),
            "missing": self.missing,
            "log_id": self.log_id,
        })
    }
}

/// Every project's state, by id; `generation` grows on every change.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub generation: u64,
    pub projects: BTreeMap<String, ProjState>,
}

#[derive(Default)]
struct HubState {
    snapshot: Snapshot,
    wake: u64,
}

#[derive(Default)]
pub struct Hub {
    state: Mutex<HubState>,
    cv: Condvar,
}

/// The state of every registered project now.
pub fn look(home: &Path) -> BTreeMap<String, ProjState> {
    let now = SystemTime::now();
    estado_core::registry::list(home)
        .into_iter()
        .map(|root| {
            let log = root.join(estado_core::project::DIR).join("log");
            let meta = std::fs::metadata(&log);
            let presence = if meta.is_ok() {
                match super::view::load_cached_board(&root) {
                    Ok(cached) => estado_core::presence::of_board(&root, &cached.board, now),
                    Err(_) => estado_core::presence::of(&root, now),
                }
            } else {
                estado_core::presence::of(&root, now)
            };
            let st = ProjState {
                log_id: super::view::log_id_of(&log),
                size: meta.as_ref().map_or(0, |m| m.len()),
                mtime: meta.as_ref().ok().and_then(|m| m.modified().ok()),
                missing: meta.is_err(),
                presence,
                root,
            };
            (super::api::project_id(&st.root), st)
        })
        .collect()
}

impl Hub {
    pub fn snapshot(&self) -> Snapshot {
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .snapshot
            .clone()
    }

    /// Wake all streams waiting in `wait_newer` without advancing `generation`
    /// (for example on shutdown or stream eviction).
    pub fn notify_all(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.wake = s.wake.wrapping_add(1);
        self.cv.notify_all();
    }

    /// Look at every project; wake the streams if anything changed.
    pub fn poll(&self, home: &Path) {
        let now = look(home);
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.snapshot.projects != now {
            s.snapshot.projects = now;
            s.snapshot.generation += 1;
            self.cv.notify_all();
        }
    }

    /// Wait up to `timeout` for a generation newer than `seen` (or an explicit `notify_all`).
    pub fn wait_newer(&self, seen: u64, timeout: Duration) -> Snapshot {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let start_wake = s.wake;
        let (s, _) = self
            .cv
            .wait_timeout_while(s, timeout, |s| {
                s.snapshot.generation <= seen && s.wake == start_wake
            })
            .unwrap_or_else(|e| e.into_inner());
        s.snapshot.clone()
    }
}

/// The events that take a client from `old` to `new`: `projects` when the set of ids
/// changed, then `changed` for each project whose state did.
pub fn diff(old: &Snapshot, new: &Snapshot) -> Vec<(&'static str, Value)> {
    let mut out = Vec::new();
    if old.projects.keys().ne(new.projects.keys()) {
        out.push((
            "projects",
            json!({ "ids": new.projects.keys().collect::<Vec<_>>() }),
        ));
    }
    for (id, st) in &new.projects {
        if old.projects.get(id) != Some(st) {
            out.push(("changed", st.json(id)));
        }
    }
    out
}

/// Feed one event stream until the client goes away or `still_allowed` says no (a
/// revoked token). Checks once per `POLL`, pings every `PING`.
pub fn stream(
    hub: &Hub,
    w: &mut impl Write,
    still_allowed: impl Fn() -> bool,
) -> std::io::Result<()> {
    let mut seen = hub.snapshot();
    let all: Vec<Value> = seen.projects.iter().map(|(id, st)| st.json(id)).collect();
    super::http::write_event(w, "hello", &json!({ "projects": all }))?;
    let mut quiet_since = Instant::now();
    loop {
        let now = hub.wait_newer(seen.generation, POLL);
        if !still_allowed() {
            return Ok(());
        }
        if now.generation != seen.generation {
            for (name, data) in diff(&seen, &now) {
                super::http::write_event(w, name, &data)?;
            }
            seen = now;
            quiet_since = Instant::now();
        } else if quiet_since.elapsed() >= PING {
            w.write_all(b": ping\n\n")?;
            w.flush()?;
            quiet_since = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(size: u64) -> ProjState {
        ProjState {
            root: "/p".into(),
            size,
            mtime: None,
            presence: Presence::Absent,
            missing: false,
            log_id: "empty".into(),
        }
    }

    fn snap(g: u64, items: &[(&str, u64)]) -> Snapshot {
        Snapshot {
            generation: g,
            projects: items.iter().map(|(k, s)| (k.to_string(), st(*s))).collect(),
        }
    }

    #[test]
    fn diff_names_what_changed() {
        let a = snap(1, &[("a", 10), ("b", 5)]);
        assert!(diff(&a, &a).is_empty());
        let b = snap(2, &[("a", 12), ("b", 5)]);
        let d = diff(&a, &b);
        assert_eq!(d.len(), 1);
        assert_eq!(
            (d[0].0, &d[0].1["id"], &d[0].1["size"]),
            ("changed", &json!("a"), &json!(12))
        );
        let c = snap(3, &[("a", 10), ("b", 5), ("c", 1)]);
        let d = diff(&a, &c);
        assert_eq!(d[0].0, "projects");
        assert_eq!(d[0].1["ids"], json!(["a", "b", "c"]));
        assert_eq!((d[1].0, &d[1].1["id"]), ("changed", &json!("c")));
    }

    #[test]
    fn wait_newer_wakes_on_change_and_times_out() {
        let hub = Hub::default();
        let t = Instant::now();
        assert_eq!(hub.wait_newer(0, Duration::from_millis(50)).generation, 0);
        assert!(t.elapsed() >= Duration::from_millis(50));
        let h = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(h.path().join(".estado")).unwrap();
        std::fs::write(h.path().join(".estado/projects"), "/nowhere/p\n").unwrap();
        hub.poll(h.path());
        assert_eq!(hub.wait_newer(0, Duration::from_secs(5)).generation, 1);
        hub.poll(h.path());
        assert_eq!(hub.snapshot().generation, 1, "no change, no new generation");
        assert!(hub.snapshot().projects.values().all(|p| p.missing));
    }

    #[test]
    fn notify_all_wakes_wait_newer_without_changing_generation() {
        use std::sync::Arc;
        let hub = Arc::new(Hub::default());
        let h2 = Arc::clone(&hub);
        let start = Instant::now();
        let waiter = std::thread::spawn(move || h2.wait_newer(0, Duration::from_secs(5)));
        std::thread::sleep(Duration::from_millis(30));
        hub.notify_all();
        let snap = waiter.join().unwrap();
        assert_eq!(snap.generation, 0);
        assert!(start.elapsed() < Duration::from_secs(1));
    }
}
