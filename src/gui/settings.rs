use std::{
    num::NonZeroU32,
    path::{Path, PathBuf},
};

use anyhow::Context;
use rust_torrent::engine::SpeedLimits;
use serde::{Deserialize, Serialize};

/// What the settings dialog edits, kept as JSON next to the torrent list.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub download_dir: PathBuf,
    pub seed: bool,
    pub down_limit: Limit,
    pub up_limit: Limit,
    /// 0 picks a free port on every launch.
    pub listen_port: u16,
    pub upnp: bool,
    pub check_updates: bool,
}

/// Kept as a switch plus a value so turning a limit off and on again restores it.
#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Limit {
    pub on: bool,
    pub kib_per_s: u32,
}

impl Limit {
    fn bps(self) -> Option<NonZeroU32> {
        NonZeroU32::new(self.kib_per_s.saturating_mul(1024)).filter(|_| self.on)
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            download_dir: PathBuf::new(),
            seed: true,
            down_limit: Limit { on: false, kib_per_s: 5_000 },
            up_limit: Limit { on: false, kib_per_s: 1_000 },
            listen_port: 0,
            upnp: true,
            check_updates: true,
        }
    }
}

impl Settings {
    pub fn load(state_dir: &Path) -> anyhow::Result<Settings> {
        let mut settings: Settings = std::fs::read(file(state_dir))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        if settings.download_dir.as_os_str().is_empty() {
            settings.download_dir = default_download_dir(state_dir).context("cannot determine a download folder")?;
        }
        Ok(settings)
    }

    pub fn save(&self, state_dir: &Path) {
        let result = std::fs::create_dir_all(state_dir)
            .and_then(|()| serde_json::to_vec_pretty(self).map_err(std::io::Error::from))
            .and_then(|bytes| std::fs::write(file(state_dir), bytes));
        if let Err(e) = result {
            eprintln!("saving settings: {e}");
        }
    }

    pub fn limits(&self) -> SpeedLimits {
        SpeedLimits {
            down_bps: self.down_limit.bps(),
            up_bps: self.up_limit.bps(),
        }
    }
}

fn file(state_dir: &Path) -> PathBuf {
    state_dir.join("settings.json")
}

fn default_download_dir(state_dir: &Path) -> Option<PathBuf> {
    // Older versions kept only the download folder, in a file of its own.
    if let Ok(saved) = std::fs::read_to_string(state_dir.join("download_dir")) {
        return Some(PathBuf::from(saved.trim_end()));
    }
    // On Linux `download_dir` is `None` unless xdg-user-dirs has been set up.
    directories::UserDirs::new().map(|u| {
        u.download_dir()
            .map(Path::to_owned)
            .unwrap_or_else(|| u.home_dir().join("Downloads"))
    })
}
