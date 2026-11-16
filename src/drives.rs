//! The drives of this PC: capacity, free space, file system.

use crate::scan::ffi;
use crate::sys::wide;
use crate::util::normalize_root;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    Optical,
    RamDisk,
    Unknown,
}

impl DriveKind {
    pub fn label(self) -> &'static str {
        match self {
            DriveKind::Fixed => "Local disk",
            DriveKind::Removable => "Removable",
            DriveKind::Network => "Network",
            DriveKind::Optical => "Optical",
            DriveKind::RamDisk => "RAM disk",
            DriveKind::Unknown => "Drive",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    /// `C:\`
    pub root: String,
    /// Volume label, may be empty.
    pub label: String,
    /// `NTFS`, `exFAT`, `FAT32`, `ReFS`... Empty when unknown (no medium).
    pub fs: String,
    pub kind: DriveKind,
    /// Capacity in bytes (0 when no medium is present).
    pub total: u64,
    /// Free bytes available.
    pub free: u64,
    /// Bytes per cluster (0 when unknown).
    pub cluster_size: u32,
}

impl Drive {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }
}

/// All mounted drive letters, in order. Drives without a medium are skipped.
pub fn list() -> Vec<Drive> {
    let _quiet = ffi::QuietErrors::new();
    let mask = unsafe { ffi::GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .filter_map(|i| query(&format!("{}:\\", (b'A' + i) as char)))
        .collect()
}

/// The drive a path lives on (`D:\Projects\x` gives the entry for `D:\`).
/// For `\\server\share\dir` the entry describes the share.
pub fn for_path(path: &str) -> Option<Drive> {
    let root = volume_root(&normalize_root(path))?;
    let _quiet = ffi::QuietErrors::new();
    query(&root)
}

/// `D:\Projects` gives `D:\`; `\\nas\share\dir` gives `\\nas\share\`.
fn volume_root(path: &str) -> Option<String> {
    let b = path.as_bytes();
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        return Some(format!("{}:\\", b[0].to_ascii_uppercase() as char));
    }
    let rest = path.strip_prefix("\\\\")?;
    let mut parts = rest.split('\\').filter(|p| !p.is_empty());
    let (server, share) = (parts.next()?, parts.next()?);
    Some(format!("\\\\{server}\\{share}\\"))
}

/// Everything about one volume root (which must end with a backslash).
/// `None` when there is no such drive or no medium in it.
fn query(root: &str) -> Option<Drive> {
    let w = wide(root);
    let kind = match unsafe { ffi::GetDriveTypeW(w.as_ptr()) } {
        1 => return None, // DRIVE_NO_ROOT_DIR
        2 => DriveKind::Removable,
        3 => DriveKind::Fixed,
        4 => DriveKind::Network,
        5 => DriveKind::Optical,
        6 => DriveKind::RamDisk,
        _ => DriveKind::Unknown,
    };
    let mut label = [0u16; 262];
    let mut fs = [0u16; 262];
    let ok = unsafe {
        ffi::GetVolumeInformationW(
            w.as_ptr(),
            label.as_mut_ptr(),
            label.len() as u32,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            fs.as_mut_ptr(),
            fs.len() as u32,
        )
    };
    if ok == 0 {
        return None; // no medium, not ready, or not reachable
    }
    let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
    let ok =
        unsafe { ffi::GetDiskFreeSpaceExW(w.as_ptr(), &mut free, &mut total, &mut total_free) };
    if ok == 0 {
        free = 0;
        total = 0;
    }
    let (mut spc, mut bps, mut fc, mut tc) = (0u32, 0u32, 0u32, 0u32);
    let ok = unsafe { ffi::GetDiskFreeSpaceW(w.as_ptr(), &mut spc, &mut bps, &mut fc, &mut tc) };
    let cluster_size = if ok != 0 { spc.saturating_mul(bps) } else { 0 };
    Some(Drive {
        root: root.to_string(),
        label: from_wide(&label),
        fs: from_wide(&fs),
        kind,
        total,
        free,
        cluster_size,
    })
}

fn from_wide(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system_root() -> String {
        let dir = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        format!("{}:\\", dir.chars().next().unwrap().to_ascii_uppercase())
    }

    #[test]
    fn system_drive_is_listed() {
        let root = system_root();
        let drives = list();
        let d = drives
            .iter()
            .find(|d| d.root == root)
            .expect("system drive listed");
        assert!(d.total > 1 << 30, "capacity {}", d.total);
        assert!(d.free <= d.total);
        assert_eq!(d.used(), d.total - d.free);
        assert!(!d.fs.is_empty());
        assert!(d.cluster_size >= 512 && d.cluster_size.is_power_of_two());
        // Sorted by letter, no duplicates.
        assert!(drives.windows(2).all(|w| w[0].root < w[1].root));
    }

    #[test]
    fn for_path_finds_the_volume() {
        let root = system_root();
        let by_root = for_path(&root).unwrap();
        let by_dir = for_path(&format!("{}Some\\Folder\\file.txt", root.to_lowercase())).unwrap();
        assert_eq!(by_root.root, root);
        assert_eq!(by_dir.root, root);
        assert_eq!(by_root.fs, by_dir.fs);
        assert_eq!(by_root.total, by_dir.total);
        assert!(for_path("").is_none());
        assert!(for_path("relative\\path").is_none());
        assert_eq!(
            volume_root("\\\\nas\\share\\a\\b").unwrap(),
            "\\\\nas\\share\\"
        );
        assert_eq!(volume_root("\\\\nas\\share").unwrap(), "\\\\nas\\share\\");
        assert!(volume_root("\\\\nas").is_none());
    }
}
