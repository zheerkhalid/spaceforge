//! Scanning a drive or folder into a [`Tree`].
//!
//! Two methods produce the same kind of tree:
//!
//! * [`mft`]: reads the NTFS master file table directly. A whole drive in
//!   seconds, but it needs administrator rights and an NTFS drive root.
//! * [`walk`]: enumerates directories in parallel. Works everywhere.
//!
//! [`scan`] picks the method and falls back to the walk whenever the fast
//! one is not possible or fails.

pub mod ffi;
pub mod mft;
pub mod walk;

use crate::drives::{self, DriveKind};
use crate::tree::Tree;
use crate::util::{is_drive_root, normalize_root};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;

/// How a scan was carried out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// The NTFS master file table was read directly.
    Mft,
    /// Directories were enumerated one by one (in parallel).
    Walk,
}

#[derive(Clone, Debug)]
pub struct ScanOptions {
    /// Try the MFT reader for NTFS drive roots when elevated.
    pub use_mft: bool,
    /// Worker threads for the walk; 0 = automatic.
    pub threads: usize,
    /// Resolve file owners.
    pub owners: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions {
            use_mft: true,
            threads: 0,
            owners: false,
        }
    }
}

/// Live counters a scan updates while it runs; the UI polls them.
#[derive(Default)]
pub struct Progress {
    pub files: AtomicU64,
    pub dirs: AtomicU64,
    pub bytes: AtomicU64,
    /// Expected number of items when known in advance (MFT records), else 0.
    pub total_hint: AtomicU64,
    /// Set to true to stop the scan; it then returns `Err("cancelled")`.
    pub cancel: AtomicBool,
    /// A folder being read right now (updated occasionally, for display).
    pub current: Mutex<String>,
}

impl Progress {
    /// Back to zero (the cancel request is kept).
    fn reset_counters(&self) {
        self.files.store(0, Ordering::Relaxed);
        self.dirs.store(0, Ordering::Relaxed);
        self.bytes.store(0, Ordering::Relaxed);
        self.total_hint.store(0, Ordering::Relaxed);
    }
}

pub struct ScanOutput {
    /// Virtual root + exactly one scan root (flag `ROOT`, name = normalised
    /// path), already aggregated.
    pub tree: Tree,
    pub method: Method,
    pub elapsed_ms: u64,
    /// Number of folders that could not be read (they carry `flags::DENIED`).
    pub denied: u32,
    /// Why the fast method was not used, or other remarks worth showing. May be empty.
    pub note: String,
}

pub const CANCELLED: &str = "cancelled";

/// What stands in the way of the fast method for this root, as a sentence
/// for the user. `None` = try it; `Some("")` = nothing worth mentioning.
fn fast_scan_obstacle(root: &str, opts: &ScanOptions) -> Option<String> {
    if !is_drive_root(root) || !opts.use_mft {
        // A folder is always walked, and switching the fast scan off is the
        // user's own choice: no remark needed.
        return Some(String::new());
    }
    let Some(drive) = drives::for_path(root) else {
        return Some(String::new());
    };
    if drive.kind == DriveKind::Network {
        return Some("Network drive: scanned folder by folder.".into());
    }
    if !drive.fs.eq_ignore_ascii_case("NTFS") {
        let fs = if drive.fs.is_empty() {
            "Unknown"
        } else {
            &drive.fs
        };
        return Some(format!("{fs} volume: scanned folder by folder."));
    }
    if !crate::sys::is_elevated() {
        return Some("Fast scan needs administrator rights.".into());
    }
    None
}

/// Is the result of an MFT scan believable next to what Windows reports for
/// the drive? Catches a reader that went wrong without noticing.
fn implausible(tree: &Tree, root: &str) -> Option<String> {
    let drive = drives::for_path(root)?;
    if drive.total == 0 {
        return None;
    }
    let on_disk = tree.node(crate::tree::ROOT).alloc;
    let used = drive.used();
    if on_disk > drive.total + drive.total / 10 {
        return Some("it found more data than the drive can hold".into());
    }
    // Shadow copies, folder indexes and metadata are not files, so some gap
    // is normal; a result below half of the used space is not.
    if used > 1 << 30 && on_disk < used / 2 {
        return Some("it found far less data than the drive holds".into());
    }
    None
}

/// The normalised, absolute form of what the user gave: `.` and `sub\dir`
/// are resolved against the current directory.
fn absolute_root(path: &str) -> String {
    let root = normalize_root(path);
    let b = root.as_bytes();
    let has_drive = b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
    if root.is_empty() || has_drive || root.starts_with("\\\\") {
        return root;
    }
    match std::path::absolute(&root) {
        Ok(p) => normalize_root(&p.to_string_lossy()),
        Err(_) => root,
    }
}

/// Scans one drive or folder. Blocking; run it on a worker thread.
pub fn scan(path: &str, opts: &ScanOptions, progress: &Progress) -> Result<ScanOutput, String> {
    let start = std::time::Instant::now();
    let root = absolute_root(path);
    if root.is_empty() {
        return Err("No folder was given.".into());
    }
    walk::check_folder(&root)?;

    let mut note = match fast_scan_obstacle(&root, opts) {
        Some(note) => note,
        None => match mft::scan_drive(&root, opts.threads, progress) {
            Ok(out) => match implausible(&out.tree, &root) {
                None => {
                    let mut note = String::new();
                    if out.dropped > 0 {
                        note = format!(
                            "{} items without a valid parent folder were left out.",
                            out.dropped
                        );
                    }
                    if opts.owners {
                        if !note.is_empty() {
                            note.push(' ');
                        }
                        note.push_str("Owners are not available with the fast scan.");
                    }
                    return Ok(ScanOutput {
                        tree: out.tree,
                        method: Method::Mft,
                        elapsed_ms: start.elapsed().as_millis() as u64,
                        denied: 0,
                        note,
                    });
                }
                Some(why) => {
                    format!("Fast scan was not used ({why}); scanned folder by folder.")
                }
            },
            Err(e) if e == CANCELLED => return Err(e),
            Err(e) => format!("Fast scan failed ({e}); scanned folder by folder."),
        },
    };
    if progress.cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    progress.reset_counters();
    let out = walk::walk(&root, opts, progress)?;
    if out.denied > 0 && note.is_empty() && is_drive_root(&root) && !crate::sys::is_elevated() {
        note = "Some folders need administrator rights.".into();
    }
    Ok(ScanOutput {
        tree: out.tree,
        method: Method::Walk,
        elapsed_ms: start.elapsed().as_millis() as u64,
        denied: out.denied,
        note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::flags;

    fn temp(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "spaceforge-scan-test-{}-mod-{tag}",
            std::process::id()
        ))
    }

    #[test]
    fn scan_a_folder() {
        let dir = temp("folder");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("inner")).unwrap();
        std::fs::write(dir.join("one.txt"), vec![0u8; 1234]).unwrap();
        std::fs::write(dir.join("inner").join("two.txt"), vec![0u8; 4321]).unwrap();
        // The path may come with a trailing separator, slashes and quotes.
        let typed = format!("\"{}/\"", dir.to_string_lossy().replace('\\', "/"));
        let progress = Progress::default();
        let result = scan(&typed, &ScanOptions::default(), &progress);
        let _ = std::fs::remove_dir_all(&dir);
        let out = result.unwrap();
        assert_eq!(out.method, Method::Walk);
        assert_eq!(out.denied, 0);
        assert_eq!(out.note, "", "a plain folder scan needs no remark");
        let t = &out.tree;
        let roots = t.roots();
        assert_eq!(roots.len(), 1);
        let root = t.node(roots[0]);
        assert_eq!(t.name(roots[0]), normalize_root(&dir.to_string_lossy()));
        assert!(root.has(flags::ROOT));
        assert_eq!((root.size, root.files, root.dirs), (5555, 2, 1));
        assert_eq!(progress.files.load(Ordering::Relaxed), 2);
        assert_eq!(progress.bytes.load(Ordering::Relaxed), 5555);
    }

    #[test]
    fn errors_are_readable() {
        let missing = temp("missing");
        let err = scan(
            &missing.to_string_lossy(),
            &ScanOptions::default(),
            &Progress::default(),
        )
        .err()
        .unwrap();
        assert!(err.starts_with("Could not open \""), "{err}");
        assert!(!err.contains("os error"), "{err}");

        let file = temp("file.txt");
        std::fs::write(&file, b"x").unwrap();
        let err = scan(
            &file.to_string_lossy(),
            &ScanOptions::default(),
            &Progress::default(),
        )
        .err();
        let _ = std::fs::remove_file(&file);
        assert!(err.unwrap().ends_with("is not a folder."));

        assert!(scan("  ", &ScanOptions::default(), &Progress::default()).is_err());
    }

    #[test]
    fn relative_paths_are_resolved() {
        assert_eq!(absolute_root("c:"), "C:\\");
        assert_eq!(absolute_root("D:/Data/"), "D:\\Data");
        assert_eq!(absolute_root("\\\\nas\\share\\"), "\\\\nas\\share");
        assert_eq!(absolute_root(" "), "");
        let here = normalize_root(&std::env::current_dir().unwrap().to_string_lossy());
        assert_eq!(absolute_root("."), here);
        let sub = absolute_root("some\\folder");
        assert!(
            sub.ends_with("\\some\\folder") && sub.len() > here.len(),
            "{sub}"
        );
    }

    #[test]
    fn cancelled_scan_says_so() {
        let dir = temp("cancel");
        std::fs::create_dir_all(&dir).unwrap();
        let progress = Progress::default();
        progress.cancel.store(true, Ordering::Relaxed);
        let err = scan(&dir.to_string_lossy(), &ScanOptions::default(), &progress).err();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(err.unwrap(), CANCELLED);
    }

    #[test]
    fn method_choice() {
        let no_mft = ScanOptions {
            use_mft: false,
            ..Default::default()
        };
        // Folders and "fast scan off" never need a remark.
        assert_eq!(
            fast_scan_obstacle("C:\\Some\\Folder", &ScanOptions::default()),
            Some(String::new())
        );
        assert_eq!(fast_scan_obstacle("C:\\", &no_mft), Some(String::new()));
        // The system drive: either we may try, or the reason is spelled out.
        let system = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let root = format!("{}\\", &system[..2]);
        match fast_scan_obstacle(&root, &ScanOptions::default()) {
            None => assert!(crate::sys::is_elevated()),
            Some(note) => assert!(
                note == "Fast scan needs administrator rights."
                    || note.ends_with("scanned folder by folder."),
                "{note}"
            ),
        }
    }
}
