//! The handful of Win32 calls the scanner and the drive list need, declared
//! directly so that their exact signatures are under our control.

#![allow(non_snake_case, clippy::upper_case_acronyms)]

use std::ffi::c_void;

pub type HANDLE = isize;
pub const INVALID_HANDLE_VALUE: HANDLE = -1;

pub const GENERIC_READ: u32 = 0x8000_0000;
pub const FILE_LIST_DIRECTORY: u32 = 0x0001;
pub const FILE_SHARE_ALL: u32 = 0x7;
pub const OPEN_EXISTING: u32 = 3;
pub const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
pub const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;

pub const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
pub const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
pub const FILE_ATTRIBUTE_SPARSE_FILE: u32 = 0x200;
pub const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
pub const FILE_ATTRIBUTE_COMPRESSED: u32 = 0x800;
pub const FILE_ATTRIBUTE_OFFLINE: u32 = 0x1000;
pub const FILE_ATTRIBUTE_RECALL_ON_OPEN: u32 = 0x0004_0000;
pub const FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;
/// Any of the "the data is not on this disk" attributes.
pub const OFFLINE_MASK: u32 =
    FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
/// Reparse tags with this bit stand for another name (junction, symlink...).
pub const REPARSE_NAME_SURROGATE: u32 = 0x2000_0000;

pub const ERROR_INVALID_FUNCTION: u32 = 1;
pub const ERROR_FILE_NOT_FOUND: u32 = 2;
pub const ERROR_NO_MORE_FILES: u32 = 18;
pub const ERROR_NOT_SUPPORTED: u32 = 50;
pub const ERROR_INVALID_PARAMETER: u32 = 87;
pub const ERROR_INVALID_LEVEL: u32 = 124;

/// `FILE_INFO_BY_HANDLE_CLASS::FileIdBothDirectoryInfo`
pub const FILE_ID_BOTH_DIRECTORY_INFO: i32 = 10;
/// `FILE_INFO_BY_HANDLE_CLASS::FileIdExtdDirectoryInfo` (Windows 8 and later)
pub const FILE_ID_EXTD_DIRECTORY_INFO: i32 = 19;
pub const FIND_EX_INFO_BASIC: i32 = 1;
pub const FIND_EX_SEARCH_NAME_MATCH: i32 = 0;
pub const FIND_FIRST_EX_LARGE_FETCH: u32 = 2;

pub const SEM_FAILCRITICALERRORS: u32 = 1;
pub const SE_FILE_OBJECT: i32 = 1;
pub const OWNER_SECURITY_INFORMATION: u32 = 1;

#[repr(C)]
pub struct WIN32_FIND_DATAW {
    pub dwFileAttributes: u32,
    pub ftCreationTime: [u32; 2],
    pub ftLastAccessTime: [u32; 2],
    pub ftLastWriteTime: [u32; 2],
    pub nFileSizeHigh: u32,
    pub nFileSizeLow: u32,
    pub dwReserved0: u32,
    pub dwReserved1: u32,
    pub cFileName: [u16; 260],
    pub cAlternateFileName: [u16; 14],
}

#[link(name = "kernel32")]
extern "system" {
    pub fn CreateFileW(
        name: *const u16,
        access: u32,
        share: u32,
        security: *mut c_void,
        disposition: u32,
        flags: u32,
        template: HANDLE,
    ) -> HANDLE;
    pub fn CloseHandle(h: HANDLE) -> i32;
    pub fn GetLastError() -> u32;
    pub fn GetFileInformationByHandleEx(h: HANDLE, class: i32, buf: *mut c_void, size: u32) -> i32;
    pub fn FindFirstFileExW(
        name: *const u16,
        info_level: i32,
        data: *mut WIN32_FIND_DATAW,
        search_op: i32,
        filter: *mut c_void,
        flags: u32,
    ) -> HANDLE;
    pub fn FindNextFileW(h: HANDLE, data: *mut WIN32_FIND_DATAW) -> i32;
    pub fn FindClose(h: HANDLE) -> i32;
    pub fn GetCompressedFileSizeW(name: *const u16, high: *mut u32) -> u32;
    pub fn SetLastError(code: u32);
    pub fn ReadFile(
        h: HANDLE,
        buf: *mut u8,
        len: u32,
        read: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
    pub fn SetFilePointerEx(h: HANDLE, distance: i64, new_pos: *mut i64, method: u32) -> i32;
    pub fn GetLogicalDrives() -> u32;
    pub fn GetDriveTypeW(root: *const u16) -> u32;
    pub fn GetVolumeInformationW(
        root: *const u16,
        name: *mut u16,
        name_len: u32,
        serial: *mut u32,
        max_component: *mut u32,
        flags: *mut u32,
        fs_name: *mut u16,
        fs_name_len: u32,
    ) -> i32;
    pub fn GetDiskFreeSpaceExW(
        root: *const u16,
        free_for_caller: *mut u64,
        total: *mut u64,
        total_free: *mut u64,
    ) -> i32;
    pub fn GetDiskFreeSpaceW(
        root: *const u16,
        sectors_per_cluster: *mut u32,
        bytes_per_sector: *mut u32,
        free_clusters: *mut u32,
        total_clusters: *mut u32,
    ) -> i32;
    pub fn SetThreadErrorMode(new_mode: u32, old_mode: *mut u32) -> i32;
    pub fn LocalFree(mem: *mut c_void) -> *mut c_void;
}

#[link(name = "advapi32")]
extern "system" {
    pub fn GetNamedSecurityInfoW(
        name: *const u16,
        object_type: i32,
        info: u32,
        owner: *mut *mut c_void,
        group: *mut *mut c_void,
        dacl: *mut *mut c_void,
        sacl: *mut *mut c_void,
        descriptor: *mut *mut c_void,
    ) -> u32;
    pub fn LookupAccountSidW(
        system: *const u16,
        sid: *const c_void,
        name: *mut u16,
        name_len: *mut u32,
        domain: *mut u16,
        domain_len: *mut u32,
        sid_use: *mut i32,
    ) -> i32;
    pub fn GetLengthSid(sid: *const c_void) -> u32;
    pub fn IsValidSid(sid: *const c_void) -> i32;
    pub fn ConvertSidToStringSidW(sid: *const c_void, out: *mut *mut u16) -> i32;
}

/// A file, directory or volume handle that closes itself.
pub struct Handle(pub HANDLE);

impl Handle {
    /// Opens an existing file, directory or volume. `path` must be NUL-terminated.
    pub fn open(path: &[u16], access: u32, flags: u32) -> Result<Handle, u32> {
        debug_assert_eq!(path.last(), Some(&0));
        let h = unsafe {
            CreateFileW(
                path.as_ptr(),
                access,
                FILE_SHARE_ALL,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                flags,
                0,
            )
        };
        if h == INVALID_HANDLE_VALUE || h == 0 {
            Err(unsafe { GetLastError() })
        } else {
            Ok(Handle(h))
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// Switches off the "there is no disk in the drive" dialogs for this thread
/// while it lives.
pub struct QuietErrors(u32);

impl QuietErrors {
    pub fn new() -> Self {
        let mut old = 0u32;
        unsafe {
            SetThreadErrorMode(SEM_FAILCRITICALERRORS, &mut old);
        }
        QuietErrors(old)
    }
}

impl Default for QuietErrors {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for QuietErrors {
    fn drop(&mut self) {
        unsafe {
            SetThreadErrorMode(self.0, std::ptr::null_mut());
        }
    }
}

/// The text Windows has for an error code, e.g. "Access is denied."
pub fn error_text(code: u32) -> String {
    let text = std::io::Error::from_raw_os_error(code as i32).to_string();
    // std appends " (os error N)"; keep only the sentence.
    match text.find(" (os error") {
        Some(i) => text[..i].to_string(),
        None => text,
    }
}
