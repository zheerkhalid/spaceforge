//! The junk cleaner: temporary files, crash reports and caches.
//!
//! [`rules`] says what there is, [`scan`] looks for it and only reads,
//! [`clean`] deletes what a scan listed, and [`guard`] refuses anything that
//! holds personal data no matter what the other three think. Folders and
//! Windows itself are handed in ([`Places`], [`System`]), so that tests work
//! on invented ones and cannot reach the real ones.

pub mod clean;
pub mod cli;
pub mod demo;
pub mod elevated;
pub mod guard;
pub mod log;
pub mod places;
pub mod rules;
pub mod scan;
pub mod system;
mod win;

#[cfg(test)]
mod tests;

pub use clean::clean;
pub use guard::Exclusions;
pub use places::{Base, Places};
pub use rules::{rule, Act, Group, Level, Rule, RULES};
pub use scan::{scan, Block, Found, Report};
pub use system::{RealSystem, System};

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

/// Everything that reaches the real folders or the real Windows calls this.
fn not_in_tests() {
    if cfg!(test) {
        panic!("a test tried to reach the real PC");
    }
}

/// Windows file time units (100 ns) in a day.
pub const FT_DAY: u64 = 864_000_000_000;

/// Days a temporary file must be untouched, unless the user says otherwise.
pub const DEFAULT_AGE_DAYS: u32 = 7;

/// What a scan or a cleaning goes by.
#[derive(Clone, Debug)]
pub struct Options {
    pub exclusions: Exclusions,
    pub min_age_days: u32,
    /// Now, Unix seconds.
    pub now: i64,
}

impl Options {
    pub fn new(now: i64) -> Options {
        Options {
            exclusions: Exclusions::default(),
            min_age_days: DEFAULT_AGE_DAYS,
            now,
        }
    }

    /// The latest file time that is old enough for a rule.
    fn cutoff(&self, age: rules::Age) -> u64 {
        let setting = self.min_age_days.max(1);
        let days = match age {
            rules::Age::Any => return u64::MAX,
            rules::Age::Setting => setting,
            rules::Age::AtLeast(n) => setting.max(n),
        };
        let now = (self.now.max(0) as u64 + 11_644_473_600) * 10_000_000;
        now.saturating_sub(days as u64 * FT_DAY)
    }
}

/// Counters the window reads while work goes on, and the stop button.
#[derive(Debug, Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub bytes: AtomicU64,
    /// Which rule is being worked on, counted in [`RULES`].
    pub rule: AtomicUsize,
    pub cancel: AtomicBool,
}

impl Progress {
    fn stopped(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
    fn add(&self, bytes: u64) {
        self.files.fetch_add(1, Ordering::Relaxed);
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
    }
}

/// Why something was left where it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Reason {
    InUse,
    Running,
    Changed,
    Young,
    Excluded,
    Protected,
    Link,
    Cloud,
    Denied,
    Refused,
    Failed,
}

impl Reason {
    pub fn text(self) -> &'static str {
        match self {
            Reason::InUse => "in use by a program",
            Reason::Running => "the program is running",
            Reason::Changed => "changed since the scan",
            Reason::Young => "too new",
            Reason::Excluded => "on your exclusion list",
            Reason::Protected => "could hold personal data",
            Reason::Link => "a link to another place",
            Reason::Cloud => "only in the cloud",
            Reason::Denied => "no permission",
            Reason::Refused => "not where it should be",
            Reason::Failed => "Windows reported an error",
        }
    }
}

impl From<win::Fail> for Reason {
    fn from(f: win::Fail) -> Reason {
        match f {
            win::Fail::InUse => Reason::InUse,
            win::Fail::Denied => Reason::Denied,
            win::Fail::Gone | win::Fail::NotEmpty => Reason::Changed,
            win::Fail::Other(_) => Reason::Failed,
        }
    }
}

/// How much was left behind for one reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skip {
    pub reason: Reason,
    pub count: u64,
    pub bytes: u64,
}

fn note_skip(list: &mut Vec<Skip>, reason: Reason, count: u64, bytes: u64) {
    match list.iter_mut().find(|s| s.reason == reason) {
        Some(s) => {
            s.count += count;
            s.bytes += bytes;
        }
        None => list.push(Skip {
            reason,
            count,
            bytes,
        }),
    }
}

/// What came of cleaning one rule.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleOutcome {
    pub id: String,
    /// Space on the disk that is free now.
    pub freed: u64,
    pub files: u64,
    pub skipped: Vec<Skip>,
    /// Some of what was skipped, by path.
    pub samples: Vec<(Reason, String)>,
    /// Said when the rule as a whole could not be carried out.
    pub note: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub rules: Vec<RuleOutcome>,
    /// Stopped by the user before the end.
    pub stopped: bool,
}

impl Outcome {
    pub fn freed(&self) -> u64 {
        self.rules.iter().map(|r| r.freed).sum()
    }
    pub fn files(&self) -> u64 {
        self.rules.iter().map(|r| r.files).sum()
    }
    /// Everything left behind, added up by reason.
    pub fn skipped(&self) -> Vec<Skip> {
        let mut all: Vec<Skip> = Vec::new();
        for s in self.rules.iter().flat_map(|r| &r.skipped) {
            note_skip(&mut all, s.reason, s.count, s.bytes);
        }
        all.sort_by_key(|s| s.reason);
        all
    }
}
