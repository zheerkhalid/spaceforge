//! Automatic snapshots: so that "what grew since last time?" has an answer
//! even when nobody thought of saving a snapshot beforehand.
//!
//! After every scan the result is saved next to the user's own snapshots,
//! under a name derived from the scanned path. Two files are kept per
//! scanned path: the latest scan and the one before it. The one before it is
//! what a fresh scan is compared with.

use crate::snapshot::{self, SnapshotMeta};
use crate::tree::{NodeId, Tree};
use std::path::{Path, PathBuf};

/// The label automatic snapshots carry (shown in the snapshot list).
pub const LABEL: &str = "Automatic";

/// The label of an automatic snapshot, with the rights the scan had. A scan
/// as administrator reads more folders, so the two kinds do not compare well.
fn label(elevated: bool) -> &'static str {
    if elevated {
        "Automatic, as administrator"
    } else {
        "Automatic, standard rights"
    }
}

/// Was the scan behind this label made with other rights than `elevated`?
/// `false` when the label does not say (snapshots of older versions).
pub fn other_rights(old_label: &str, elevated: bool) -> bool {
    old_label == label(!elevated)
}

/// A scan only pushes the previous one out when that one is at least this
/// old. Scanning three times in an afternoon must not leave "an hour ago" as
/// the only thing to compare with.
pub const MIN_GAP: i64 = 6 * 3600;

/// The earlier scan a fresh one is compared with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Baseline {
    pub path: PathBuf,
    pub meta: SnapshotMeta,
}

/// A file-name-safe short form of a scanned path: `C:\` becomes `c`,
/// `D:\My Projects` becomes `d-my-projects`. Never empty.
fn readable(root: &str) -> String {
    let mut out = String::new();
    for c in root.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 40 {
            break;
        }
    }
    let out = out.trim_end_matches('-');
    if out.is_empty() {
        "scan".to_string()
    } else {
        out.to_string()
    }
}

/// FNV-1a over the lower-cased path: keeps two paths apart whose readable
/// forms are the same (`D:\a b` and `D:\a-b`, or names in other scripts).
fn path_hash(root: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for c in root.chars().flat_map(|c| c.to_lowercase()) {
        let mut buf = [0u8; 4];
        for b in c.encode_utf8(&mut buf).bytes() {
            h ^= b as u32;
            h = h.wrapping_mul(0x0100_0193);
        }
    }
    h
}

fn file_name(root: &str, which: &str) -> String {
    format!(
        "auto-{}-{:08x}-{which}.{}",
        readable(root),
        path_hash(root),
        snapshot::EXTENSION
    )
}

/// Where the latest automatic snapshot of `root` lives inside `dir`.
pub fn latest_path(dir: &Path, root: &str) -> PathBuf {
    dir.join(file_name(root, "latest"))
}

/// Where the one before it lives.
pub fn previous_path(dir: &Path, root: &str) -> PathBuf {
    dir.join(file_name(root, "previous"))
}

/// Was this snapshot file written by [`record`]?
pub fn is_automatic(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with("auto-"))
}

/// Saves the scan root `root` as the latest automatic snapshot in `dir` and
/// returns the earlier scan to compare it with, if there is one.
///
/// Only the two files that belong to this scanned path are ever replaced.
///
/// `elevated` says whether the scan ran as administrator; the label keeps it.
pub fn record(
    tree: &Tree,
    root: NodeId,
    dir: &Path,
    now: i64,
    elevated: bool,
) -> Result<Option<Baseline>, String> {
    if !tree.is_live(root) {
        return Err("That scan is no longer in the view.".into());
    }
    let root_path = tree.path(root);
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("Could not create the snapshot folder: {e}"))?;
    let (latest, previous) = (latest_path(dir, &root_path), previous_path(dir, &root_path));
    // The new file is complete before an older one is touched: a full disk
    // must not cost the scans there are.
    let fresh = dir.join(file_name(&root_path, "new"));
    snapshot::save_root(tree, root, &fresh, label(elevated), now)?;
    let place = || -> std::io::Result<()> {
        if snapshot::read_meta(&latest).is_ok_and(|m| now - m.created >= MIN_GAP) {
            std::fs::rename(&latest, &previous)?;
        }
        std::fs::rename(&fresh, &latest)
    };
    place().map_err(|e| {
        let _ = std::fs::remove_file(&fresh);
        format!("Could not replace the previous scan: {e}")
    })?;
    Ok(snapshot::read_meta(&previous).ok().map(|meta| Baseline {
        path: previous,
        meta,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::ROOT;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(test: &str) -> TempDir {
            let dir = std::env::temp_dir()
                .join(format!("spaceforge-history-{}-{test}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            TempDir(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scan(path: &str, size: u64) -> (Tree, NodeId) {
        let mut t = Tree::new();
        let r = t.add_root(path, 0);
        t.add(r, "data.bin", 0, size, size, 100);
        t.aggregate();
        (t, r)
    }

    #[test]
    fn names_are_safe_and_distinct() {
        assert_eq!(readable("C:\\"), "c");
        assert_eq!(readable("D:\\My Projects\\x"), "d-my-projects-x");
        assert_eq!(readable("\\\\"), "scan");
        assert!(readable(&"x".repeat(300)).len() <= 40);
        let dir = Path::new("S");
        let a = latest_path(dir, "D:\\a b");
        let b = latest_path(dir, "D:\\a-b");
        assert_ne!(a, b);
        // The same place in another letter case is the same file.
        assert_eq!(latest_path(dir, "d:\\A B"), a);
        // Names in other scripts stay apart too.
        assert_ne!(
            latest_path(dir, "D:\\بەڵگەنامەکان"),
            latest_path(dir, "D:\\وێنەکان")
        );
        assert_ne!(a, previous_path(dir, "D:\\a b"));
        for p in [&a, &b] {
            let name = p.file_name().unwrap().to_str().unwrap();
            assert!(name.is_ascii() && !name.contains(['\\', ':', ' ']));
            assert!(is_automatic(p));
        }
        assert!(!is_automatic(Path::new("S\\scan-2026-01-01.sfsnap")));
    }

    #[test]
    fn the_scan_before_is_kept_to_compare_with() {
        let dir = TempDir::new("rotate");
        let t0 = 1_800_000_000;
        // First scan ever: nothing to compare with.
        let (a, ra) = scan("D:\\Data", 1000);
        assert_eq!(record(&a, ra, &dir.0, t0, false).unwrap(), None);
        // Again an hour later: the first is too fresh to become "before".
        let (b, rb) = scan("D:\\Data", 2000);
        assert_eq!(record(&b, rb, &dir.0, t0 + 3600, false).unwrap(), None);
        // The next day: the scan from an hour in is what we compare with.
        let (c, rc) = scan("D:\\Data", 5000);
        let base = record(&c, rc, &dir.0, t0 + 86_400, true).unwrap().unwrap();
        assert_eq!(base.meta.created, t0 + 3600);
        assert_eq!(base.meta.size, 2000);
        assert!(base.meta.label.starts_with(LABEL));
        assert!(other_rights(&base.meta.label, true) && !other_rights(&base.meta.label, false));
        assert!(!other_rights(LABEL, true) && !other_rights(LABEL, false));
        assert_eq!(base.path, previous_path(&dir.0, "D:\\Data"));
        // And a minute later the same one still is.
        let (d, rd) = scan("D:\\Data", 6000);
        let base = record(&d, rd, &dir.0, t0 + 86_460, true).unwrap().unwrap();
        assert_eq!(base.meta.created, t0 + 3600);
        let latest = snapshot::read_meta(&latest_path(&dir.0, "D:\\Data")).unwrap();
        assert_eq!((latest.created, latest.size), (t0 + 86_460, 6000));
        // Two files per scanned path, never more.
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2);

        // Another scanned path has its own pair and no history yet.
        let (e, re) = scan("E:\\", 7);
        assert_eq!(record(&e, re, &dir.0, t0 + 90_000, true).unwrap(), None);
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 3);
    }

    #[test]
    fn only_one_root_of_several_is_saved() {
        let dir = TempDir::new("one-of-two");
        let mut t = Tree::new();
        let c = t.add_root("C:\\", 0);
        t.add(c, "a.bin", 0, 10, 10, 1);
        let d = t.add_root("D:\\", 0);
        t.add(d, "b.bin", 0, 500, 500, 1);
        t.aggregate();
        record(&t, d, &dir.0, 1_800_000_000, false).unwrap();
        let (meta, loaded) = snapshot::load(&latest_path(&dir.0, "D:\\")).unwrap();
        assert_eq!(meta.roots, vec!["D:\\".to_string()]);
        assert_eq!(loaded.node(ROOT).size, 500);
        assert!(record(&t, 9999, &dir.0, 1, false).is_err());
    }
}
