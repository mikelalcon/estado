//! Process facts for `estado wait`: who is my parent, is that process still there.
//! Linux reads `/proc/<pid>/stat`; macOS asks the kernel through `proc_pidinfo`.

/// A running process: its parent, start time and executable name.
struct Info {
    ppid: u32,
    /// Start time as `seconds.microseconds` (Linux: clock ticks since boot).
    start: String,
    comm: String,
}

/// What the kernel says about a pid.
enum Probe {
    /// Running.
    Running(Info),
    /// Exited but not yet reaped (as good as gone), or not there at all.
    Gone,
    /// The kernel would not say (another user's process, say).
    Unknown,
}

#[cfg(target_os = "linux")]
fn probe(pid: u32) -> Probe {
    let text = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Probe::Gone,
        Err(_) => return Probe::Unknown,
    };
    // "pid (comm) S ppid ...": comm may hold spaces and parentheses.
    let Some(rest) = text.rfind(')').and_then(|i| text.get(i + 1..)) else {
        return Probe::Unknown;
    };
    let mut f = rest.split_whitespace();
    let state = f.next();
    let ppid = f.next().and_then(|p| p.parse().ok());
    // Field 22 (starttime) is the 20th after the ")": state is the 1st.
    let start = f.nth(17).map(String::from);
    let comm = text
        .find('(')
        .zip(text.rfind(')'))
        .and_then(|(a, b)| text.get(a + 1..b))
        .map(String::from);
    match (state, ppid, start, comm) {
        (Some("Z" | "X"), ..) => Probe::Gone,
        (Some(_), Some(ppid), Some(start), Some(comm)) => {
            Probe::Running(Info { ppid, start, comm })
        }
        _ => Probe::Unknown,
    }
}

#[cfg(target_os = "macos")]
fn probe(pid: u32) -> Probe {
    // SAFETY: an all-zero proc_bsdinfo is valid plain data.
    let mut b: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `b` is a correctly sized proc_bsdinfo that the kernel fills in.
    let n = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut b as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    if n == size {
        return if b.pbi_status == libc::SZOMB {
            Probe::Gone
        } else {
            let comm: Vec<u8> = b
                .pbi_comm
                .iter()
                .take_while(|c| **c != 0)
                .map(|c| *c as u8)
                .collect();
            Probe::Running(Info {
                ppid: b.pbi_ppid,
                start: format!("{}.{:06}", b.pbi_start_tvsec, b.pbi_start_tvusec),
                comm: String::from_utf8_lossy(&comm).into_owned(),
            })
        };
    }
    // A zombie reports ESRCH here, like a pid that never existed.
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH) => Probe::Gone,
        _ => Probe::Unknown,
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn probe(_pid: u32) -> Probe {
    Probe::Unknown
}

/// The parent of `pid`, if the process is running.
pub fn parent_of(pid: u32) -> Option<u32> {
    match probe(pid) {
        Probe::Running(i) => Some(i.ppid),
        _ => None,
    }
}

/// Is `pid` a running process? (A zombie is not.)
pub fn alive(pid: u32) -> bool {
    match probe(pid) {
        Probe::Running(_) => true,
        Probe::Gone => false,
        Probe::Unknown => {
            // Signal 0 tells "gone" (ESRCH) from "not ours" (EPERM, running).
            // SAFETY: signal 0 only checks that the process exists.
            let r = unsafe { libc::kill(pid as libc::pid_t, 0) };
            r == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        }
    }
}

/// A pid worth trusting when read from a file: not 0, 1 or anything `kill` would
/// read as a process group (negative once cast).
pub fn valid_pid(pid: u64) -> Option<u32> {
    (pid > 1 && pid <= i32::MAX as u64).then_some(pid as u32)
}

/// `(start time, executable name)` of a running process.
pub fn identity(pid: u32) -> Option<(String, String)> {
    valid_pid(pid as u64)?;
    match probe(pid) {
        Probe::Running(i) => Some((i.start, i.comm)),
        _ => None,
    }
}

/// Ask `pid` to stop (SIGTERM). Best effort; refuses pids that are not plain processes.
pub fn terminate(pid: u32) {
    if valid_pid(pid as u64).is_none() {
        return;
    }
    // SAFETY: plain kill(2) on a pid read from our own registration file.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
}

/// The parent process of this one.
pub fn parent() -> u32 {
    std::os::unix::process::parent_id()
}

/// The agent process that (indirectly) started this one: the parent's parent.
/// Under Claude Code the parent is a `zsh -c` wrapper and the agent is above it.
/// Falls back to the parent when there is no usable grandparent.
pub fn agent_pid() -> u32 {
    let parent = parent();
    parent_of(parent).filter(|g| *g > 1).unwrap_or(parent)
}

/// A path or word quoted for a shell command line, only when it needs it.
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%=,".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_process_ids_are_trusted() {
        for bad in [0u64, 1, i32::MAX as u64 + 1, 99_999_999_999, u64::MAX] {
            assert_eq!(valid_pid(bad), None, "{bad}");
        }
        assert_eq!(valid_pid(2), Some(2));
        assert_eq!(valid_pid(i32::MAX as u64), Some(i32::MAX as u32));
    }

    #[test]
    fn identity_names_this_process() {
        let (start, comm) = identity(std::process::id()).unwrap();
        assert!(!start.is_empty() && !comm.is_empty());
        assert_eq!(identity(0), None);
    }
}
