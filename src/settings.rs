//! User settings, stored as JSON in `%LOCALAPPDATA%\SpaceForge\settings.json`.

use serde::{Deserialize, Serialize};
use std::io::Write;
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
        Settings::load_reporting(dir).0
    }

    /// Like [`Settings::load`]; the text says what was wrong with the file.
    /// What cannot be used is replaced by defaults, everything else is kept,
    /// and a copy of the damaged file stays in the folder.
    pub fn load_reporting(dir: &Path) -> (Settings, Option<String>) {
        let path = dir.join("settings.json");
        let (mut s, note) = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Settings>(&bytes) {
                Ok(s) => (s, None),
                Err(_) => {
                    let _ = std::fs::write(dir.join("settings.damaged.json"), &bytes);
                    let s = match serde_json::from_slice(&bytes) {
                        Ok(serde_json::Value::Object(found)) => Settings::salvage(found),
                        _ => Settings::default(),
                    };
                    let note = "The settings file was damaged. What could not be read was reset; \
                                the old file was kept as settings.damaged.json.";
                    (s, Some(note.to_string()))
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Settings::default(), None),
            Err(e) => {
                let note = format!("The settings could not be read ({e}); defaults are used.");
                (Settings::default(), Some(note))
            }
        };
        s.top_n = s.top_n.clamp(10, 5000);
        s.threads = s.threads.min(64);
        s.recent.truncate(8);
        (s, note)
    }

    /// Takes over every field that is valid on its own.
    fn salvage(found: serde_json::Map<String, serde_json::Value>) -> Settings {
        let mut good = Settings::default();
        for (key, value) in found {
            let Ok(serde_json::Value::Object(mut all)) = serde_json::to_value(&good) else {
                break;
            };
            all.insert(key, value);
            if let Ok(s) = serde_json::from_value(serde_json::Value::Object(all)) {
                good = s;
            }
        }
        good
    }

    pub fn save(&self, dir: &Path) -> Result<(), String> {
        crate::sys::guard_write()?;
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        crate::util::write_file(&dir.join("settings.json"), |f| f.write_all(json.as_bytes()))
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
        // One bad value costs only itself, and the old file is kept.
        let text = r#"{"theme":"Purple","recycle":false,"recent":["D:\\X"],"top_n":-3}"#;
        std::fs::write(dir.join("settings.json"), text).unwrap();
        let (s, note) = Settings::load_reporting(&dir);
        assert!(!s.recycle && s.recent == ["D:\\X"] && s.top_n == 200);
        assert_eq!(s.theme, ThemeChoice::Dark);
        assert!(note.unwrap().contains("damaged"));
        let kept = std::fs::read_to_string(dir.join("settings.damaged.json")).unwrap();
        assert_eq!(kept, text);
        // Saving replaces the file in one step and leaves nothing else behind.
        s.save(&dir).unwrap();
        assert_eq!(Settings::load_reporting(&dir), (s, None));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
