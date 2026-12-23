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
    /// Junk rules the user switched on that are off by default, by id.
    pub clean_on: Vec<String>,
    /// Junk rules the user switched off that are on by default, by id.
    pub clean_off: Vec<String>,
    /// Folders, files and patterns the junk cleaner leaves alone.
    pub clean_exclude: Vec<String>,
    /// Days a temporary file must be untouched before it counts as junk.
    pub clean_min_age: u32,
    /// Remind of a cleaning after this many days; 0 = never.
    pub clean_remind_days: u32,
    /// When the reminder was switched on, Unix seconds.
    pub clean_remind_since: i64,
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
            clean_on: Vec::new(),
            clean_off: Vec::new(),
            clean_exclude: Vec::new(),
            clean_min_age: crate::junk::DEFAULT_AGE_DAYS,
            clean_remind_days: 0,
            clean_remind_since: 0,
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
        s.clean_min_age = s.clean_min_age.clamp(1, 365);
        s.clean_remind_days = s.clean_remind_days.min(365);
        (s, note)
    }

    /// What the junk cleaner goes by.
    pub fn clean_options(&self, now: i64) -> crate::junk::Options {
        crate::junk::Options {
            exclusions: crate::junk::Exclusions::new(&self.clean_exclude),
            min_age_days: self.clean_min_age,
            now,
        }
    }

    /// Is this junk rule ticked? Its default, unless the user changed it.
    pub fn clean_ticked(&self, rule: &crate::junk::Rule) -> bool {
        let changed = if rule.default_on() {
            &self.clean_off
        } else {
            &self.clean_on
        };
        rule.cleanable() && (rule.default_on() != changed.iter().any(|id| id == rule.id))
    }

    pub fn set_clean_ticked(&mut self, rule: &crate::junk::Rule, on: bool) {
        self.clean_on.retain(|id| id != rule.id);
        self.clean_off.retain(|id| id != rule.id);
        match (rule.default_on(), on) {
            (true, false) => self.clean_off.push(rule.id.into()),
            (false, true) if rule.cleanable() => self.clean_on.push(rule.id.into()),
            _ => {}
        }
    }

    /// Should the window remind of a cleaning? `last`: when one was made.
    pub fn clean_due(&self, last: Option<i64>, now: i64) -> bool {
        let from = last.unwrap_or(0).max(self.clean_remind_since);
        self.clean_remind_days > 0 && now - from >= self.clean_remind_days as i64 * 86_400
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

    #[test]
    fn files_from_before_the_junk_cleaner_load_with_its_defaults() {
        let dir =
            std::env::temp_dir().join(format!("spaceforge-settings-old-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // As SpaceForge 1.2 wrote it.
        let old = r#"{"theme":"Light","by_alloc":true,"use_mft":false,"owners":false,"threads":4,
            "treemap_free_space":true,"treemap_pane":false,"recycle":true,"top_n":100,
            "recent":["D:\\X"],"auto_snapshots":false}"#;
        std::fs::write(dir.join("settings.json"), old).unwrap();
        let (mut s, note) = Settings::load_reporting(&dir);
        assert_eq!(note, None);
        assert!(s.by_alloc && !s.auto_snapshots && s.threads == 4);
        assert_eq!((s.clean_min_age, s.clean_remind_days), (7, 0));
        for r in crate::junk::RULES {
            assert_eq!(s.clean_ticked(r), r.default_on(), "{}", r.id);
        }
        // Choices are remembered as what differs from the defaults.
        let rule = |id| crate::junk::rule(id).unwrap();
        s.set_clean_ticked(rule("chrome"), false);
        s.set_clean_ticked(rule("npm"), true);
        s.set_clean_ticked(rule("windows-old"), true);
        s.clean_exclude = vec!["*.keep".into()];
        s.clean_min_age = 0;
        s.save(&dir).unwrap();
        let mut s = Settings::load(&dir);
        assert!(!s.clean_ticked(rule("chrome")) && s.clean_ticked(rule("npm")));
        assert!(!s.clean_ticked(rule("windows-old")));
        assert_eq!((s.clean_min_age, s.clean_exclude.len()), (1, 1));
        s.set_clean_ticked(rule("chrome"), true);
        s.set_clean_ticked(rule("npm"), false);
        assert!(s.clean_on.is_empty() && s.clean_off.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_reminder_is_off_until_asked_for() {
        const DAY: i64 = 86_400;
        let mut s = Settings::default();
        assert!(!s.clean_due(None, 1000 * DAY));
        s.clean_remind_days = 30;
        s.clean_remind_since = 1000 * DAY;
        assert!(!s.clean_due(None, 1029 * DAY));
        assert!(s.clean_due(None, 1030 * DAY));
        assert!(!s.clean_due(Some(1020 * DAY), 1030 * DAY));
        assert!(s.clean_due(Some(1020 * DAY), 1050 * DAY));
    }
}
