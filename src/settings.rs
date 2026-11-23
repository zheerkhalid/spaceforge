//! User settings, stored as JSON in `%LOCALAPPDATA%\SpaceForge\settings.json`.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThemeChoice {
    Dark,
    Light,
    System,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    /// Rank and draw by size on disk instead of logical size.
    pub by_alloc: bool,
    /// Read the NTFS master file table directly when running as administrator.
    pub use_mft: bool,
    /// Look up who owns each file (slower on the directory walk).
    pub owners: bool,
    /// Worker threads for the directory walk; 0 = automatic.
    pub threads: usize,
    /// Show the free space of the drive as a block in the treemap.
    pub treemap_free_space: bool,
    /// Show the treemap below the folder tree.
    pub treemap_pane: bool,
    /// Delete to the Recycle Bin by default.
    pub recycle: bool,
    /// How many entries the "largest" lists show.
    pub top_n: usize,
    /// Folders scanned most recently (newest first).
    pub recent: Vec<String>,
    /// Keep the last two scans of every scanned place as automatic
    /// snapshots, to show what grew since last time.
    pub auto_snapshots: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: ThemeChoice::Dark,
            by_alloc: false,
            use_mft: true,
            owners: false,
            threads: 0,
            treemap_free_space: false,
            treemap_pane: true,
            recycle: true,
            top_n: 200,
            recent: Vec::new(),
            auto_snapshots: true,
        }
    }
}

impl Settings {
    pub fn load(dir: &Path) -> Settings {
        let mut s: Settings = std::fs::read_to_string(dir.join("settings.json"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        s.top_n = s.top_n.clamp(10, 5000);
        s.threads = s.threads.min(64);
        s.recent.truncate(8);
        s
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        crate::sys::guard_write()?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("settings.json"), json)
            .map_err(|e| format!("Could not save settings: {e}"))
    }

    /// Remembers a scanned path at the front of the recent list.
    pub fn remember(&mut self, path: &str) {
        self.recent.retain(|p| !p.eq_ignore_ascii_case(path));
        self.recent.insert(0, path.to_string());
        self.recent.truncate(8);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_tolerant_loading() {
        let dir =
            std::env::temp_dir().join(format!("spaceforge-settings-test-{}", std::process::id()));
        assert_eq!(Settings::load(&dir), Settings::default());
        let mut s = Settings {
            theme: ThemeChoice::Light,
            by_alloc: true,
            top_n: 50,
            ..Default::default()
        };
        s.remember("D:\\Projects");
        s.remember("C:\\");
        s.remember("d:\\projects");
        assert_eq!(s.recent, vec!["d:\\projects", "C:\\"]);
        s.save(&dir).unwrap();
        assert_eq!(Settings::load(&dir), s);
        // Partial files keep defaults for the rest; broken files fall back entirely.
        std::fs::write(
            dir.join("settings.json"),
            r#"{"theme":"System","future_option":true,"top_n":999999}"#,
        )
        .unwrap();
        let loaded = Settings::load(&dir);
        assert_eq!(loaded.theme, ThemeChoice::System);
        assert!(loaded.use_mft);
        assert_eq!(loaded.top_n, 5000);
        std::fs::write(dir.join("settings.json"), "{{{").unwrap();
        assert_eq!(Settings::load(&dir), Settings::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
