//! The history of cleanings: when, how much, which rules. No file names.

use super::Outcome;
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::{Path, PathBuf};

const FILE: &str = "cleanings.json";
/// Older entries are dropped.
const KEEP: usize = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    #[default]
    Window,
    CommandLine,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    /// Unix seconds.
    pub at: i64,
    pub freed: u64,
    pub files: u64,
    pub skipped: u64,
    pub source: Source,
    /// Rule ids with what each one freed.
    pub rules: Vec<(String, u64)>,
}

impl Entry {
    pub fn of(outcome: &Outcome, at: i64, source: Source) -> Entry {
        Entry {
            at,
            freed: outcome.freed(),
            files: outcome.files(),
            skipped: outcome.skipped().iter().map(|s| s.count).sum(),
            source,
            rules: outcome
                .rules
                .iter()
                .filter(|r| r.files > 0)
                .map(|r| (r.id.clone(), r.freed))
                .collect(),
        }
    }
}

fn file(dir: &Path) -> PathBuf {
    dir.join(FILE)
}

/// All entries, newest first.
pub fn load(dir: &Path) -> Vec<Entry> {
    let mut list: Vec<Entry> = std::fs::read(file(dir))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    list.sort_by_key(|e| std::cmp::Reverse(e.at));
    list
}

/// Adds an entry. A damaged file is kept aside, never silently replaced.
pub fn append(dir: &Path, entry: Entry) -> Result<(), String> {
    crate::sys::guard_write()?;
    let path = file(dir);
    let mut list: Vec<Entry> = match std::fs::read(&path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(list) => list,
            Err(_) => {
                let _ = std::fs::write(dir.join("cleanings.damaged.json"), &bytes);
                Vec::new()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("The history could not be read: {e}")),
    };
    list.push(entry);
    list.sort_by_key(|e| std::cmp::Reverse(e.at));
    list.truncate(KEEP);
    let json = serde_json::to_vec_pretty(&list).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir)
        .and_then(|_| crate::util::write_file(&path, |f| f.write_all(&json)))
        .map_err(|e| format!("The history could not be saved: {e}"))
}
