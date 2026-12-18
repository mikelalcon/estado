//! Ctrl+G: edit the current draft in `$VISUAL` / `$EDITOR` (#162).
//!
//! The event loop suspends the TUI (see `tui::suspended`), runs [`edit_text`] with
//! [`editor_command`], and puts the result back into the draft without sending it. Tests pass
//! their own command (a shell script), so no real editor is ever launched by them.

use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// `$VISUAL`, then `$EDITOR`, then `nvim` if it is on `PATH`, else `vi`.
pub fn editor_command() -> String {
    pick_editor(
        std::env::var("VISUAL").ok(),
        std::env::var("EDITOR").ok(),
        on_path("nvim"),
    )
}

/// The editor to run given the two variables (a blank one counts as unset) and whether `nvim`
/// is installed.
pub fn pick_editor(visual: Option<String>, editor: Option<String>, has_nvim: bool) -> String {
    [visual, editor]
        .into_iter()
        .flatten()
        .map(|cmd| cmd.trim().to_string())
        .find(|cmd| !cmd.is_empty())
        .unwrap_or_else(|| if has_nvim { "nvim" } else { "vi" }.to_string())
}

fn on_path(bin: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(bin).is_file()))
}

/// Write `text` to a private temp file, run `command` on it and return what it saved. The file
/// is removed afterwards, whatever happened.
pub fn edit_text(command: &str, text: &str) -> io::Result<String> {
    let path = temp_path();
    write_private(&path, text)?;
    let result = run_editor(command, &path).and_then(|()| std::fs::read_to_string(&path));
    let _ = std::fs::remove_file(&path);
    result
}

fn temp_path() -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!("estado-draft-{}-{nanos}.md", std::process::id()))
}

/// Drafts can be private: only the user may read the temp file.
fn write_private(path: &Path, text: &str) -> io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)?.write_all(text.as_bytes())
}

/// Run the editor on `path` and wait for it. On Unix the command goes through `sh`, so values
/// like `code -w` or `nvim -c startinsert` work.
fn run_editor(command: &str, path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let status = Command::new("sh")
        .arg("-c")
        .arg(format!("{command} \"$1\""))
        .arg("estado-editor")
        .arg(path)
        .status()?;
    #[cfg(not(unix))]
    let status = {
        let mut parts = command.split_whitespace();
        let bin = parts.next().unwrap_or("notepad");
        Command::new(bin).args(parts).arg(path).status()?
    };
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "`{command}` exited with {status}"
        )))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::{edit_text, pick_editor};
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    #[test]
    fn visual_wins_over_editor_then_nvim_then_vi() {
        let s = |v: &str| Some(v.to_string());
        assert_eq!(pick_editor(s("code -w"), s("nano"), true), "code -w");
        assert_eq!(pick_editor(None, s("nano"), true), "nano");
        assert_eq!(
            pick_editor(s("  "), s("nano"), true),
            "nano",
            "blank is unset"
        );
        assert_eq!(pick_editor(None, None, true), "nvim");
        assert_eq!(pick_editor(None, None, false), "vi");
    }

    /// A fake editor: appends to the file it is given and records that file's path.
    fn fake_editor(dir: &std::path::Path, body: &str) -> PathBuf {
        let script = dir.join("fake-editor.sh");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).expect("write script");
        let mut perm = std::fs::metadata(&script).expect("meta").permissions();
        perm.set_mode(0o755);
        std::fs::set_permissions(&script, perm).expect("chmod");
        script
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("estado-editor-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        dir
    }

    #[test]
    fn edit_text_round_trips_through_the_editor_and_removes_the_temp_file() {
        let dir = scratch_dir("roundtrip");
        let seen = dir.join("seen-path");
        let script = fake_editor(
            &dir,
            &format!(
                "printf '%s' \"$1\" > '{}'\nprintf ' world\\n' >> \"$1\"",
                seen.display()
            ),
        );
        let out = edit_text(&script.display().to_string(), "hello").expect("edited");
        assert_eq!(out, "hello world\n");
        let temp = PathBuf::from(std::fs::read_to_string(&seen).expect("editor ran"));
        assert!(!temp.exists(), "temp file {temp:?} is removed");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failing_editor_is_an_error() {
        let dir = scratch_dir("fails");
        let script = fake_editor(&dir, "exit 3");
        assert!(edit_text(&script.display().to_string(), "draft").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
