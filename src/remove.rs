//! What stands between "yes, delete it" and the disk.
//!
//! A scan can be hours old when the user deletes something from it. By then
//! another USB stick may have the drive letter, or a folder on the way may
//! have been replaced by a link to somewhere else. A [`Target`] remembers
//! what the user saw and is held against the disk right before anything goes.

use crate::sys;
use crate::tree::{flags, NodeId, Tree};
use crate::util::long_path;
use std::fs::Metadata;
use std::io::ErrorKind;
use std::os::windows::fs::MetadataExt;
use std::path::Path;

/// Is this a folder, or a link that stands for one?
pub(crate) fn is_folder(meta: &Metadata) -> bool {
    meta.file_attributes() & crate::scan::ffi::FILE_ATTRIBUTE_DIRECTORY != 0
}

/// One file or folder as the scan saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub path: String,
    /// The scan root it was found under.
    pub root: String,
    pub is_dir: bool,
    /// A junction or symbolic link: only the link itself may go.
    pub is_link: bool,
    /// Serial number of the volume that was scanned, when it was known.
    pub volume: Option<u32>,
}

/// Why a target is not what the scan saw.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// It is not there any more.
    Gone,
    /// The drive or something on the way is different now.
    Changed(String),
}

impl Problem {
    pub fn text(&self, path: &str) -> String {
        match self {
            Problem::Gone => format!("\"{path}\" does not exist any more."),
            Problem::Changed(why) => why.clone(),
        }
    }
}

impl Target {
    /// The node `id` of a scan; `volume` as [`sys::volume_serial`] gave it
    /// when the scan was made.
    pub fn of(tree: &Tree, id: NodeId, volume: Option<u32>) -> Target {
        let n = tree.node(id);
        Target {
            path: tree.path(id),
            root: tree.path(tree.root_of(id)),
            is_dir: n.is_dir(),
            is_link: n.has(flags::REPARSE),
            volume,
        }
    }

    /// Is the item on the disk still the one the scan saw?
    pub fn check(&self) -> Result<(), Problem> {
        let look = |path: &str| Path::new(&long_path(path)).symlink_metadata();
        let changed = |what: String| Err(Problem::Changed(format!("{what} Scan it again first.")));

        let root = &self.root;
        if std::fs::metadata(long_path(root)).is_err() {
            return changed(format!("\"{root}\" cannot be reached."));
        }
        if self.volume.is_some() && sys::volume_serial(root) != self.volume {
            return changed(format!("\"{root}\" is on a different drive now."));
        }
        // The scan never goes through links, so a link between the root and
        // the item was put there later and leads somewhere else.
        let base = root.trim_end_matches('\\').len();
        for (i, _) in self.path.match_indices('\\').filter(|&(i, _)| i > base) {
            let folder = &self.path[..i];
            match look(folder) {
                Ok(m) if is_folder(&m) && !m.file_type().is_symlink() => {}
                Ok(_) => {
                    return changed(format!("\"{folder}\" is not the scanned folder any more."))
                }
                Err(e) if missing(&e) => return Err(Problem::Gone),
                Err(e) => return changed(format!("\"{folder}\" cannot be read ({e}).")),
            }
        }
        match look(&self.path) {
            Ok(m) => {
                let same_kind = is_folder(&m) == self.is_dir;
                // For a folder it decides what goes: the link or the contents.
                if !same_kind || (self.is_dir && m.file_type().is_symlink() != self.is_link) {
                    return changed(format!("\"{}\" was replaced since the scan.", self.path));
                }
                Ok(())
            }
            Err(e) if missing(&e) => Err(Problem::Gone),
            Err(e) => changed(format!("\"{}\" cannot be read ({e}).", self.path)),
        }
    }

    /// Deletes the item, if it still is what the scan saw.
    pub fn remove(&self, permanent: bool) -> Result<(), String> {
        sys::guard_write()?;
        self.check().map_err(|p| p.text(&self.path))?;
        if permanent {
            sys::delete_permanently(&self.path)
        } else {
            sys::recycle(&self.path)
        }
    }
}

fn missing(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{self, Progress, ScanOptions};
    use crate::tree::ROOT;
    use std::path::PathBuf;

    struct Dir(PathBuf);
    impl Dir {
        fn new(test: &str) -> Dir {
            let dir = std::env::temp_dir()
                .join(format!("spaceforge-remove-{}-{test}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }
        fn file(&self, name: &str) -> PathBuf {
            let p = self.0.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"data").unwrap();
            p
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            // Removes links themselves, never what they point to.
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn link(at: &Path, to: &Path) {
        let ok = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(at)
            .arg(to)
            .output()
            .unwrap();
        assert!(ok.status.success());
    }

    fn target(dir: &Dir, scanned: &str, name: &str) -> Target {
        let root = dir.0.join(scanned).to_string_lossy().into_owned();
        let opts = ScanOptions {
            use_mft: false,
            ..Default::default()
        };
        let t = scan::scan(&root, &opts, &Progress::default()).unwrap().tree;
        let want = format!("{}\\{name}", t.path(t.roots()[0]));
        let mut found = None;
        t.walk(ROOT, |id, _| {
            if t.path(id) == want {
                found = Some(id);
            }
        });
        let volume = sys::volume_serial(&root);
        assert!(volume.is_some());
        Target::of(&t, found.expect("scanned"), volume)
    }

    #[test]
    fn an_unchanged_item_goes_and_a_missing_one_is_reported() {
        let dir = Dir::new("plain");
        let file = dir.file("scan\\sub\\a.txt");
        let t = target(&dir, "scan", "sub\\a.txt");
        assert_eq!(t.check(), Ok(()));
        t.remove(true).unwrap();
        assert!(!file.exists());
        assert_eq!(t.check(), Err(Problem::Gone));
        assert!(t.remove(true).unwrap_err().contains("does not exist"));
    }

    #[test]
    fn a_folder_that_became_a_link_does_not_lead_elsewhere() {
        let dir = Dir::new("swapped");
        dir.file("scan\\a\\b\\doc.txt");
        let precious = dir.file("precious\\b\\doc.txt");
        let inside = target(&dir, "scan", "a\\b\\doc.txt");
        let folder = target(&dir, "scan", "a");
        std::fs::remove_dir_all(dir.0.join("scan\\a")).unwrap();
        link(&dir.0.join("scan\\a"), &dir.0.join("precious"));
        assert!(matches!(inside.check(), Err(Problem::Changed(_))));
        assert!(inside.remove(true).is_err());
        assert!(folder.remove(true).is_err());
        assert!(precious.exists());
    }

    #[test]
    fn a_link_goes_alone_and_a_folder_in_its_place_stays() {
        let dir = Dir::new("link");
        let precious = dir.file("precious\\doc.txt");
        std::fs::create_dir_all(dir.0.join("scan")).unwrap();
        let at = dir.0.join("scan\\jump");
        link(&at, &dir.0.join("precious"));
        let t = target(&dir, "scan", "jump");
        assert!(t.is_link && t.is_dir);
        t.remove(true).unwrap();
        assert!(at.symlink_metadata().is_err() && precious.exists());
        // Now a real folder has the name: its contents were never shown.
        let real = dir.file("scan\\jump\\new.txt");
        assert!(t.remove(true).unwrap_err().contains("replaced"));
        assert!(real.exists());
    }

    #[test]
    fn another_drive_or_kind_is_refused() {
        let dir = Dir::new("drive");
        let file = dir.file("scan\\a.txt");
        let mut t = target(&dir, "scan", "a.txt");
        t.volume = t.volume.map(|v| v ^ 1);
        assert!(t.remove(true).unwrap_err().contains("different drive"));
        assert!(file.exists());
        t.volume = None; // not known: the other checks still hold
        assert_eq!(t.check(), Ok(()));
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(matches!(t.check(), Err(Problem::Changed(_))));
    }
}
