//! Files and folders by handle.
//!
//! Cleaning works from open folder handles, never from paths: a child is
//! opened by its name *relative to* the handle of its folder, links are opened
//! as links and refused, and a file is deleted through the very handle that
//! was just compared with the scan. A folder that is swapped for a junction
//! between two steps therefore leads nowhere: there is no path to follow.

#![allow(non_snake_case, clippy::upper_case_acronyms)]

use crate::scan::ffi::{self, Handle, HANDLE};
use crate::sys::wide;
use crate::util::long_path;
use std::ffi::c_void;

const DELETE: u32 = 0x0001_0000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const FILE_READ_DATA: u32 = 0x1;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const SHARE_READ_WRITE: u32 = 0x3;

const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const FILE_OPEN: u32 = 1;
const FILE_DIRECTORY_FILE: u32 = 0x1;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
const FILE_NON_DIRECTORY_FILE: u32 = 0x40;
const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_OPEN_NO_RECALL: u32 = 0x0040_0000;

const FILE_BASIC_INFO_CLASS: i32 = 0;
const FILE_STANDARD_INFO_CLASS: i32 = 1;
const FILE_DISPOSITION_INFO_CLASS: i32 = 4;
const FILE_ID_BOTH_DIRECTORY_RESTART_INFO: i32 = 11;
const FILE_DISPOSITION_INFO_EX_CLASS: i32 = 21;
const DISPOSITION_DELETE: u32 = 0x1;
const DISPOSITION_POSIX: u32 = 0x2;
const DISPOSITION_IGNORE_READONLY: u32 = 0x10;

#[repr(C)]
struct UNICODE_STRING {
    Length: u16,
    MaximumLength: u16,
    Buffer: *const u16,
}

#[repr(C)]
struct OBJECT_ATTRIBUTES {
    Length: u32,
    RootDirectory: HANDLE,
    ObjectName: *const UNICODE_STRING,
    Attributes: u32,
    SecurityDescriptor: *const c_void,
    SecurityQualityOfService: *const c_void,
}

#[repr(C)]
struct IO_STATUS_BLOCK {
    Status: isize,
    Information: usize,
}

#[repr(C)]
#[derive(Default)]
struct FILE_BASIC_INFO {
    Creation: i64,
    LastAccess: i64,
    LastWrite: i64,
    Change: i64,
    Attributes: u32,
}

#[repr(C)]
#[derive(Default)]
struct FILE_STANDARD_INFO {
    AllocationSize: i64,
    EndOfFile: i64,
    NumberOfLinks: u32,
    DeletePending: u8,
    Directory: u8,
}

#[repr(C)]
#[derive(Default)]
struct BY_HANDLE_FILE_INFORMATION {
    Attributes: u32,
    Creation: [u32; 2],
    LastAccess: [u32; 2],
    LastWrite: [u32; 2],
    VolumeSerial: u32,
    SizeHigh: u32,
    SizeLow: u32,
    Links: u32,
    IndexHigh: u32,
    IndexLow: u32,
}

#[link(name = "ntdll")]
extern "system" {
    fn NtCreateFile(
        handle: *mut HANDLE,
        access: u32,
        attributes: *const OBJECT_ATTRIBUTES,
        io: *mut IO_STATUS_BLOCK,
        allocation: *const i64,
        file_attributes: u32,
        share: u32,
        disposition: u32,
        options: u32,
        ea: *const c_void,
        ea_len: u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn SetFileInformationByHandle(h: HANDLE, class: i32, buf: *const c_void, size: u32) -> i32;
    fn GetFileInformationByHandle(h: HANDLE, info: *mut BY_HANDLE_FILE_INFORMATION) -> i32;
    fn GetFinalPathNameByHandleW(h: HANDLE, buf: *mut u16, len: u32, flags: u32) -> u32;
}

/// Why Windows would not do something with an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fail {
    Gone,
    InUse,
    Denied,
    NotEmpty,
    Other(u32),
}

impl Fail {
    fn from_code(code: u32) -> Fail {
        match code {
            // file / path not found, delete pending
            2 | 3 | 303 => Fail::Gone,
            // sharing or lock violation, mapped by a program
            32 | 33 | 1224 => Fail::InUse,
            5 | 1314 => Fail::Denied,
            145 => Fail::NotEmpty,
            c => Fail::Other(c),
        }
    }

    fn from_status(status: i32) -> Fail {
        match status as u32 {
            0xC000_0056 => Fail::Gone, // STATUS_DELETE_PENDING, else "denied"
            _ => Fail::from_code(unsafe { RtlNtStatusToDosError(status) }),
        }
    }

    fn last() -> Fail {
        Fail::from_code(unsafe { ffi::GetLastError() })
    }
}

/// One entry of a folder listing. Times are Windows file times.
#[derive(Clone, Debug)]
pub struct Entry {
    pub name: Box<[u16]>,
    pub attrs: u32,
    pub size: u64,
    pub alloc: u64,
    pub written: u64,
    /// The latest of created, written and changed (renamed, moved here...).
    pub newest: u64,
    pub id: u64,
}

impl Entry {
    pub fn is_dir(&self) -> bool {
        self.attrs & ffi::FILE_ATTRIBUTE_DIRECTORY != 0
    }
}

/// What an open handle really is.
#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub attrs: u32,
    pub size: u64,
    pub alloc: u64,
    pub written: u64,
    pub newest: u64,
    pub id: u64,
    pub links: u32,
}

pub struct Item(Handle);

impl Item {
    /// Opens a folder by path. Only used for the well-known folder a rule
    /// starts from; a link in *that* path (a profile moved to another drive)
    /// is the user's own arrangement and is followed.
    pub fn base(path: &str) -> Result<Item, Fail> {
        let _quiet = ffi::QuietErrors::new();
        let path = wide(&long_path(path));
        let look = FILE_READ_ATTRIBUTES | SYNCHRONIZE;
        let flags = ffi::FILE_FLAG_BACKUP_SEMANTICS;
        Handle::open(&path, look | ffi::FILE_LIST_DIRECTORY, flags)
            .or_else(|_| Handle::open(&path, look, flags))
            .map(Item)
            .map_err(Fail::from_code)
    }

    fn open(&self, name: &[u16], access: u32, share: u32, options: u32) -> Result<Item, Fail> {
        // A name, not a path: nothing that could lead out of this folder.
        let bad = |c: &u16| *c == b'\\' as u16 || *c == b'/' as u16 || *c == 0;
        let dots = name.iter().all(|c| *c == b'.' as u16);
        if name.is_empty() || name.len() > 255 || dots || name.iter().any(bad) {
            return Err(Fail::Other(123));
        }
        let text = UNICODE_STRING {
            Length: (name.len() * 2) as u16,
            MaximumLength: (name.len() * 2) as u16,
            Buffer: name.as_ptr(),
        };
        let attributes = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: self.0 .0,
            ObjectName: &text,
            Attributes: OBJ_CASE_INSENSITIVE,
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        let mut io = IO_STATUS_BLOCK {
            Status: 0,
            Information: 0,
        };
        let mut handle: HANDLE = 0;
        let status = unsafe {
            NtCreateFile(
                &mut handle,
                access | SYNCHRONIZE,
                &attributes,
                &mut io,
                std::ptr::null(),
                0,
                share,
                FILE_OPEN,
                options | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
                std::ptr::null(),
                0,
            )
        };
        if status < 0 {
            Err(Fail::from_status(status))
        } else {
            Ok(Item(Handle(handle)))
        }
    }

    /// A folder on the way to the one that matters: need not be readable.
    pub fn step(&self, name: &[u16]) -> Result<Item, Fail> {
        self.open(
            name,
            FILE_READ_ATTRIBUTES,
            ffi::FILE_SHARE_ALL,
            FILE_DIRECTORY_FILE,
        )
    }

    /// A subfolder, for reading only. Others may still rename it.
    pub fn folder(&self, name: &[u16]) -> Result<Item, Fail> {
        self.open(
            name,
            ffi::FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
            ffi::FILE_SHARE_ALL,
            FILE_DIRECTORY_FILE,
        )
    }

    /// A subfolder that nobody can rename, move or delete while it is open.
    pub fn folder_pinned(&self, name: &[u16]) -> Result<Item, Fail> {
        self.open(
            name,
            ffi::FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
            SHARE_READ_WRITE,
            FILE_DIRECTORY_FILE,
        )
    }

    /// Like [`Item::folder_pinned`], with the right to delete it.
    pub fn folder_to_delete(&self, name: &[u16]) -> Result<Item, Fail> {
        self.open(
            name,
            ffi::FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | DELETE,
            SHARE_READ_WRITE,
            FILE_DIRECTORY_FILE,
        )
    }

    /// A file, for us alone: fails with [`Fail::InUse`] when any program has it open.
    pub fn file_to_delete(&self, name: &[u16]) -> Result<Item, Fail> {
        self.open(
            name,
            FILE_READ_ATTRIBUTES | DELETE,
            0,
            FILE_NON_DIRECTORY_FILE | FILE_OPEN_NO_RECALL,
        )
    }

    /// Does a program hold this file so that nobody else may read it? That is
    /// how browsers mark a profile as being in use. Changes nothing.
    pub fn is_held(&self, name: &str) -> bool {
        let name: Vec<u16> = name.encode_utf16().collect();
        let open = self.open(
            &name,
            FILE_READ_DATA,
            ffi::FILE_SHARE_ALL,
            FILE_NON_DIRECTORY_FILE | FILE_OPEN_NO_RECALL,
        );
        matches!(open, Err(Fail::InUse))
    }

    pub fn info(&self) -> Result<Info, Fail> {
        let h = self.0 .0;
        let mut by = BY_HANDLE_FILE_INFORMATION::default();
        let mut basic = FILE_BASIC_INFO::default();
        let mut std_info = FILE_STANDARD_INFO::default();
        let ok = unsafe {
            GetFileInformationByHandle(h, &mut by) != 0
                && ffi::GetFileInformationByHandleEx(
                    h,
                    FILE_BASIC_INFO_CLASS,
                    &mut basic as *mut _ as *mut c_void,
                    std::mem::size_of::<FILE_BASIC_INFO>() as u32,
                ) != 0
                && ffi::GetFileInformationByHandleEx(
                    h,
                    FILE_STANDARD_INFO_CLASS,
                    &mut std_info as *mut _ as *mut c_void,
                    std::mem::size_of::<FILE_STANDARD_INFO>() as u32,
                ) != 0
        };
        if !ok {
            return Err(Fail::last());
        }
        Ok(Info {
            attrs: basic.Attributes,
            size: std_info.EndOfFile.max(0) as u64,
            alloc: std_info.AllocationSize.max(0) as u64,
            written: basic.LastWrite.max(0) as u64,
            newest: basic.LastWrite.max(basic.Creation).max(basic.Change).max(0) as u64,
            id: (by.IndexHigh as u64) << 32 | by.IndexLow as u64,
            links: std_info.NumberOfLinks,
        })
    }

    /// Where this handle really is, as `C:\...`.
    pub fn final_path(&self) -> Option<String> {
        let mut buf = vec![0u16; 1024];
        loop {
            let n = unsafe {
                GetFinalPathNameByHandleW(self.0 .0, buf.as_mut_ptr(), buf.len() as u32, 0)
            } as usize;
            if n == 0 {
                return None;
            }
            if n < buf.len() {
                let text = String::from_utf16_lossy(&buf[..n]);
                return Some(crate::util::normalize_root(&text));
            }
            buf.resize(n + 1, 0);
        }
    }

    /// Everything directly inside this folder.
    pub fn list(&self) -> Result<Vec<Entry>, Fail> {
        const LEN: usize = 64 * 1024;
        // u64 for the alignment the records need.
        let mut buf = vec![0u64; LEN / 8];
        let mut out = Vec::new();
        let mut class = FILE_ID_BOTH_DIRECTORY_RESTART_INFO;
        loop {
            let ok = unsafe {
                ffi::GetFileInformationByHandleEx(
                    self.0 .0,
                    class,
                    buf.as_mut_ptr() as *mut c_void,
                    LEN as u32,
                )
            };
            if ok == 0 {
                return match unsafe { ffi::GetLastError() } {
                    ffi::ERROR_NO_MORE_FILES => Ok(out),
                    // An empty FAT folder reports "file not found".
                    ffi::ERROR_FILE_NOT_FOUND if out.is_empty() => Ok(out),
                    code => Err(Fail::from_code(code)),
                };
            }
            class = ffi::FILE_ID_BOTH_DIRECTORY_INFO;
            let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, LEN) };
            let mut at = 0usize;
            loop {
                let Some(e) = parse_entry(bytes, at) else {
                    return Err(Fail::Other(13));
                };
                let (next, entry) = e;
                if let Some(entry) = entry {
                    out.push(entry);
                }
                if next == 0 {
                    break;
                }
                at += next;
            }
        }
    }

    /// Deletes what this handle is, now and through this handle.
    pub fn delete(&self) -> Result<(), Fail> {
        let h = self.0 .0;
        let flags = DISPOSITION_DELETE | DISPOSITION_POSIX | DISPOSITION_IGNORE_READONLY;
        let ok = unsafe {
            SetFileInformationByHandle(
                h,
                FILE_DISPOSITION_INFO_EX_CLASS,
                &flags as *const _ as *const c_void,
                4,
            )
        };
        if ok != 0 {
            return Ok(());
        }
        let code = unsafe { ffi::GetLastError() };
        if !matches!(
            code,
            ffi::ERROR_INVALID_FUNCTION
                | ffi::ERROR_NOT_SUPPORTED
                | ffi::ERROR_INVALID_PARAMETER
                | ffi::ERROR_INVALID_LEVEL
        ) {
            return Err(Fail::from_code(code));
        }
        // Drives that are not NTFS, and old versions of Windows 10.
        let yes = 1u8;
        let ok = unsafe {
            SetFileInformationByHandle(
                h,
                FILE_DISPOSITION_INFO_CLASS,
                &yes as *const _ as *const c_void,
                1,
            )
        };
        if ok != 0 {
            Ok(())
        } else {
            Err(Fail::last())
        }
    }
}

/// Reads one `FILE_ID_BOTH_DIR_INFO` record; `None` for the entry when it is
/// `.` or `..`, `None` altogether when the record makes no sense.
fn parse_entry(b: &[u8], at: usize) -> Option<(usize, Option<Entry>)> {
    let u32_at = |o: usize| -> Option<u32> {
        Some(u32::from_le_bytes(
            b.get(at + o..at + o + 4)?.try_into().ok()?,
        ))
    };
    let u64_at = |o: usize| -> Option<u64> {
        Some(u64::from_le_bytes(
            b.get(at + o..at + o + 8)?.try_into().ok()?,
        ))
    };
    let next = u32_at(0)? as usize;
    let name_len = u32_at(60)? as usize;
    let name: Vec<u16> = b
        .get(at + 104..at + 104 + name_len)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let dot = b'.' as u16;
    if name == [dot] || name == [dot, dot] {
        return Some((next, None));
    }
    let written = u64_at(24)?;
    let entry = Entry {
        attrs: u32_at(56)?,
        size: u64_at(40)?,
        alloc: u64_at(48)?,
        written,
        newest: written.max(u64_at(8)?).max(u64_at(32)?),
        id: u64_at(96)?,
        name: name.into_boxed_slice(),
    };
    Some((next, Some(entry)))
}
