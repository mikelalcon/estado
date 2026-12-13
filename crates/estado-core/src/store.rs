use crate::event::Event;
use crate::format::{HEADER, LogLine, parse_all, render_entry};
use crate::replay::{Board, replay};
use jiff::ZonedDateTime;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub enum CmdError {
    Usage(String),
    Io(String),
}

impl CmdError {
    pub fn exit_code(&self) -> i32 {
        match self {
            CmdError::Usage(_) => 2,
            CmdError::Io(_) => 3,
        }
    }
}

impl std::fmt::Display for CmdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CmdError::Usage(m) | CmdError::Io(m) => f.write_str(m),
        }
    }
}

impl std::error::Error for CmdError {}

pub struct Store {
    pub root: PathBuf,
}

impl Store {
    pub fn new(root: PathBuf) -> Store {
        Store { root }
    }

    pub fn log_path(&self) -> PathBuf {
        self.root.join(crate::project::DIR).join("log")
    }

    fn lock_path(&self) -> PathBuf {
        self.root.join(crate::project::DIR).join("lock")
    }

    pub fn read(&self) -> Result<Vec<LogLine>, CmdError> {
        let p = self.log_path();
        match fs::read(&p) {
            Ok(b) => Ok(parse_all(&String::from_utf8_lossy(&b))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(CmdError::Io(format!("cannot read {}: {e}", p.display()))),
        }
    }

    pub fn board(&self) -> Result<Board, CmdError> {
        Ok(replay(&self.read()?))
    }

    pub fn transact<T>(
        &self,
        f: impl FnOnce(&Board) -> Result<(Event, T), CmdError>,
    ) -> Result<T, CmdError> {
        self.transact_at(&crate::clock::now(), f)
    }

    pub fn transact_at<T>(
        &self,
        now: &ZonedDateTime,
        f: impl FnOnce(&Board) -> Result<(Event, T), CmdError>,
    ) -> Result<T, CmdError> {
        let stamp = crate::clock::stamp(now);
        self.transact_many(|board| {
            let (ev, out) = f(board)?;
            Ok((vec![render_entry(&stamp, ev.name(), &ev.args())], out))
        })
    }

    /// Like `transact_at`, but `f` may return `None` to skip: nothing is written.
    pub fn transact_opt_at(
        &self,
        now: &ZonedDateTime,
        f: impl FnOnce(&Board) -> Result<Option<Event>, CmdError>,
    ) -> Result<bool, CmdError> {
        let stamp = crate::clock::stamp(now);
        self.transact_many(|board| {
            Ok(match f(board)? {
                Some(ev) => (vec![render_entry(&stamp, ev.name(), &ev.args())], true),
                None => (Vec::new(), false),
            })
        })
    }

    /// Under the lock, let `f` look at the board and return already-rendered
    /// lines; all of them are appended in ONE write.
    pub fn transact_many<T>(
        &self,
        f: impl FnOnce(&Board) -> Result<(Vec<String>, T), CmdError>,
    ) -> Result<T, CmdError> {
        let lock = self.lock()?;
        let board = self.board()?;
        let (lines, out) = f(&board)?;
        if lines.is_empty() {
            return Ok(out);
        }
        let p = self.log_path();
        let io = |e: std::io::Error| CmdError::Io(format!("cannot write {}: {e}", p.display()));
        let existed = p.exists();
        let mut file = OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&p)
            .map_err(io)?;
        let mut data = String::new();
        let len = file.metadata().map_err(io)?.len();
        if !existed || len == 0 {
            data.push_str(HEADER);
            data.push('\n');
        } else {
            // A log whose last line has no newline (hand edit, torn write):
            // finish that line first so the new event is not glued onto it.
            let mut last = [0u8; 1];
            file.seek(SeekFrom::Start(len - 1)).map_err(io)?;
            file.read_exact(&mut last).map_err(io)?;
            if last[0] != b'\n' {
                data.push('\n');
            }
        }
        for line in &lines {
            data.push_str(line);
            data.push('\n');
        }
        file.write_all(data.as_bytes()).map_err(io)?;
        drop(lock);
        Ok(out)
    }

    fn lock(&self) -> Result<File, CmdError> {
        let p = self.lock_path();
        let io = |e: std::io::Error| CmdError::Io(format!("cannot lock {}: {e}", p.display()));
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&p)
            .map_err(io)?;
        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(TryLockError::WouldBlock) => {
                    if start.elapsed() >= Duration::from_secs(5) {
                        return Err(CmdError::Io("log is locked".into()));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(TryLockError::Error(e)) => return Err(io(e)),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transact_appends_one_stamped_line() {
        let d = tempfile::tempdir().unwrap();
        let root = crate::project::init(d.path()).unwrap();
        let store = Store::new(root);
        let now: ZonedDateTime = "2026-12-10T15:12:03+00:00[UTC]".parse().unwrap();
        store
            .transact_at(&now, |b| {
                Ok((
                    Event::NewTask {
                        id: b.alloc_task(None),
                        title: "x".into(),
                    },
                    (),
                ))
            })
            .unwrap();
        let text = std::fs::read_to_string(store.log_path()).unwrap();
        assert_eq!(
            text.lines().last().unwrap(),
            "2026-12-10T15:12:03+00:00 NEW_TASK 1 \"x\""
        );
        assert_eq!(text.lines().count(), 2);
        assert_eq!(store.read().unwrap().len(), 2);
    }

    fn add_task(store: &Store, title: &str) -> String {
        store
            .transact(|b| {
                let id = b.alloc_task(None);
                Ok((
                    Event::NewTask {
                        id,
                        title: title.into(),
                    },
                    id.to_string(),
                ))
            })
            .unwrap()
    }

    #[test]
    fn missing_final_newline_does_not_glue_or_reuse_ids() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::new(crate::project::init(d.path()).unwrap());
        assert_eq!(add_task(&store, "a"), "1");
        assert_eq!(add_task(&store, "b"), "2");
        let t = std::fs::read_to_string(store.log_path()).unwrap();
        std::fs::write(store.log_path(), t.trim_end_matches('\n')).unwrap();
        assert_eq!(add_task(&store, "c"), "3");
        assert_eq!(add_task(&store, "d"), "4");
        assert_eq!(store.board().unwrap().current().visible_tasks().len(), 4);
    }

    #[test]
    fn invalid_utf8_byte_does_not_break_reads_or_writes() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::new(crate::project::init(d.path()).unwrap());
        add_task(&store, "a");
        let mut bytes = std::fs::read(store.log_path()).unwrap();
        bytes.extend_from_slice(b"2026-12-10T15:12:03+00:00 NEW_TASK 2 \"caf\xff\"\n");
        std::fs::write(store.log_path(), bytes).unwrap();
        assert_eq!(add_task(&store, "c"), "3");
        assert!(store.read().is_ok());
    }

    #[test]
    fn closure_error_writes_nothing() {
        let d = tempfile::tempdir().unwrap();
        let store = Store::new(crate::project::init(d.path()).unwrap());
        let now: ZonedDateTime = "2026-12-10T15:12:03+00:00[UTC]".parse().unwrap();
        let r: Result<(), _> = store.transact_at(&now, |_| Err(CmdError::Usage("no".into())));
        assert_eq!(r.unwrap_err().exit_code(), 2);
        assert_eq!(
            std::fs::read_to_string(store.log_path()).unwrap(),
            "# estado log v1\n"
        );
    }
}
