//! Small, secret-free TUI preferences (#165), kept next to the client config as
//! `~/.estado/v2/tui.json` (or `$ESTADO_V2_HOME/tui.json`):
//!
//! ```json
//! { "theme": "dracula" }
//! ```
//!
//! Only UI choices live here, never tokens. The file is written atomically (temp file + rename,
//! mode 0600 on Unix) and a missing, unreadable or corrupt file is ignored: the TUI just starts
//! with defaults.

use super::theme::Preset;
use estado_client::v2::ServerConfigStore;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub const FILE_NAME: &str = "tui.json";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TuiSettings {
    /// Last colour preset (a [`Preset::slug`]); unknown names are ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
}

impl TuiSettings {
    /// `~/.estado/v2/tui.json`, beside `servers.json`.
    pub fn default_path() -> Option<PathBuf> {
        ServerConfigStore::default_v2_home()
            .ok()
            .map(|dir| dir.join(FILE_NAME))
    }

    /// Read settings; anything missing or unparsable yields the defaults.
    pub fn load(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default()
    }

    /// The saved preset, if it names a known one.
    pub fn theme(&self) -> Option<Preset> {
        self.theme.as_deref().and_then(Preset::from_name)
    }

    pub fn set_theme(&mut self, preset: Preset) {
        self.theme = Some(preset.slug().to_string());
    }

    /// Write atomically: a private temp file in the same directory, then rename over `path`.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let dir = path
            .parent()
            .filter(|d| !d.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(dir)?;
        let json = serde_json::to_string_pretty(self).map_err(io::Error::other)?;
        let tmp = dir.join(format!(".{FILE_NAME}.{}.tmp", std::process::id()));
        let mut opts = OpenOptions::new();
        opts.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let written = opts.open(&tmp).and_then(|mut f| {
            f.write_all(json.as_bytes())?;
            f.write_all(b"\n")?;
            f.sync_all()
        });
        if let Err(e) = written.and_then(|()| fs::rename(&tmp, path)) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }
}

/// The preset to launch with: an explicit `--theme` wins, then the saved choice, then Terminal
/// Default.
pub fn launch_theme(flag: Option<Preset>, saved: &TuiSettings) -> Preset {
    flag.or_else(|| saved.theme()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_through_a_private_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join(FILE_NAME);
        assert_eq!(
            TuiSettings::load(&path),
            TuiSettings::default(),
            "missing file"
        );

        let mut s = TuiSettings::default();
        s.set_theme(Preset::TokyoNight);
        s.save(&path).expect("save");
        let raw = fs::read_to_string(&path).expect("read back");
        assert!(raw.contains("\"theme\": \"tokyo-night\""), "{raw}");
        assert_eq!(TuiSettings::load(&path).theme(), Some(Preset::TokyoNight));

        // Overwrite in place; no temp files left behind.
        s.set_theme(Preset::Nord);
        s.save(&path).expect("save again");
        assert_eq!(TuiSettings::load(&path).theme(), Some(Preset::Nord));
        let names: Vec<_> = fs::read_dir(path.parent().expect("dir"))
            .expect("list")
            .map(|e| e.expect("entry").file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from(FILE_NAME)]);

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn corrupt_or_unknown_settings_are_ignored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(FILE_NAME);
        fs::write(&path, "{ not json").expect("write");
        assert_eq!(TuiSettings::load(&path), TuiSettings::default());

        fs::write(&path, r#"{"theme":"solarized","future":1}"#).expect("write");
        let s = TuiSettings::load(&path);
        assert_eq!(s.theme(), None, "unknown preset name is ignored");
        assert_eq!(launch_theme(None, &s), Preset::TerminalDefault);
    }

    #[test]
    fn theme_flag_beats_the_saved_choice() {
        let mut saved = TuiSettings::default();
        assert_eq!(launch_theme(None, &saved), Preset::TerminalDefault);
        saved.set_theme(Preset::Light);
        assert_eq!(launch_theme(None, &saved), Preset::Light);
        assert_eq!(launch_theme(Some(Preset::Dracula), &saved), Preset::Dracula);
    }
}
