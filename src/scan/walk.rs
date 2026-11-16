//! Parallel directory walk: the scan method for folders, for volumes that are
//! not NTFS and for processes without administrator rights.
//!
//! Each directory is opened once and read in bulk with
//! `GetFileInformationByHandleEx`, which returns names, both sizes,
//! attributes, times, reparse tags and file ids for hundreds of entries per
//! system call. A pool of threads shares one stack of directories still to
//! read; a thread reads a whole directory into its own scratch buffers and
//! then takes the tree lock once to add all entries, so the lock is held for
//! microseconds per directory.
//!
//! Three ways to list a directory, tried in this order; the first one the
//! volume supports is used for the rest of the scan:
//!
//! 1. `FileIdExtdDirectoryInfo`: everything we need and no 8.3 short names.
//! 2. `FileIdBothDirectoryInfo`: the same data plus the short name. Asking
//!    for short names is expensive (NTFS apparently has to look them up);
//!    measured on one folder with 16,700 files this class took 9 s
//!    against 0.09 s for the class above, so it is only the second choice.
//! 3. `FindFirstFileExW` (FAT, exFAT, some network shares): no file ids, and
//!    the size on disk is worked out from the cluster size.

use super::ffi::{self, Handle};
use super::{Progress, ScanOptions, CANCELLED};
use crate::sys::wide;
use crate::tree::{flags, NodeId, Tree};
use crate::util::{filetime_to_unix, long_path, normalize_root};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// What the walk produces.
pub struct WalkOutput {
    /// Virtual root + one scan root, aggregated.
    pub tree: Tree,
    /// Folders that could not be read.
    pub denied: u32,
}

/// Bytes per bulk directory read: several hundred entries per system call.
/// Measured with 4 KB to 256 KB (also a small first read followed by large
/// ones): no difference beyond noise, because the time goes into opening
/// the directories, not into reading them.
const DIR_BUFFER_BYTES: usize = 64 * 1024;

/// `FileIdExtdDirectoryInfo`.
const MODE_EXTD: u8 = 0;
/// `FileIdBothDirectoryInfo`.
const MODE_BOTH: u8 = 1;
/// `FindFirstFileExW`.
const MODE_FIND: u8 = 2;

const BACKSLASH: u16 = b'\\' as u16;

/// The thread count used when `ScanOptions::threads` is 0: one per logical
/// processor, at least 4 and at most 32.
///
/// Measured with `examples/scanbench` (NTFS on an SSD, warm cache, 16
/// logical processors, the PC busy with other work, so the numbers are
/// noisy). Seconds for a program folder with 225,000 files in 24,000
/// folders, and for a component store with 143,000 hard-linked files in
/// 50,500 folders:
///
/// ```text
/// threads            1     2     4     8     16    32
/// program folder     7.3   3.0   3.2   2.6   1.7   1.3
/// component store    19.6  12.6  10.1  9.7   8.9   8.7
/// ```
///
/// Nearly all of the time is spent inside the kernel (a profile showed 60
/// to 80 % in opening the directories, 15 to 30 % in reading them and under
/// 2 % in our own code including the tree lock). Ordinary folders keep
/// gaining up to and a little beyond the processor count, because the
/// opens also wait; folders full of hard links stop at about 4 threads,
/// apparently because NTFS has to look at each such file itself, and more
/// threads neither help nor hurt there. A whole system drive (4.4 million
/// files, 1.5 million folders) took 3 min 01 s with 16 threads and
/// 2 min 43 s with 32. One thread per logical processor takes most of what
/// there is to gain without flooding a hard disk with requests.
pub fn default_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(4, 32)
}

/// Walks `path` (any form [`normalize_root`] accepts).
pub fn walk(path: &str, opts: &ScanOptions, progress: &Progress) -> Result<WalkOutput, String> {
    walk_impl(path, opts, progress, MODE_EXTD)
}

/// A directory still to be read.
struct Work {
    node: NodeId,
    /// `\\?\C:\dir\sub\`: always ends with a backslash, no NUL.
    path: Vec<u16>,
}

struct Queue {
    stack: Vec<Work>,
    /// Workers that are reading a directory right now (and may push more).
    active: usize,
    stop: bool,
}

struct Build {
    tree: Tree,
    /// (file id, node) of every file, for the hard link pass after the walk.
    ids: Vec<(u64, NodeId)>,
    denied: u32,
}

struct Shared<'a> {
    queue: Mutex<Queue>,
    wake: Condvar,
    build: Mutex<Build>,
    progress: &'a Progress,
    /// How directories are listed (`MODE_*`); only ever moves forward, when
    /// the volume turns out not to support an information class.
    mode: AtomicU8,
    cluster: u64,
    owners: Option<Mutex<HashMap<Vec<u8>, Arc<str>>>>,
}

/// One directory entry, parked in a worker's scratch list until the whole
/// directory has been read.
struct Entry {
    size: u64,
    alloc: u64,
    mtime: i64,
    id: u64,
    name_off: u32,
    name_len: u16,
    flags: u16,
    descend: bool,
    /// Index into the worker's owner list, or `u32::MAX`.
    owner: u32,
}

pub(crate) fn walk_impl(
    path: &str,
    opts: &ScanOptions,
    progress: &Progress,
    first_mode: u8,
) -> Result<WalkOutput, String> {
    let root = normalize_root(path);
    let mut root_path: Vec<u16> = long_path(&root).encode_utf16().collect();
    if root_path.last() != Some(&BACKSLASH) {
        root_path.push(BACKSLASH);
    }
    let _quiet = ffi::QuietErrors::new();
    // Fail early, with a readable message, when the root itself is closed to us.
    open_dir(&root_path).map_err(|code| {
        format!(
            "Could not open \"{root}\": {}",
            ffi::error_text(code).trim_end_matches('.')
        )
    })?;

    let mut tree = Tree::new();
    let root_node = tree.add_root(&root, 0);
    let cluster = crate::drives::for_path(&root)
        .map(|d| d.cluster_size as u64)
        .unwrap_or(0);
    let shared = Shared {
        queue: Mutex::new(Queue {
            stack: vec![Work {
                node: root_node,
                path: root_path.clone(),
            }],
            active: 0,
            stop: false,
        }),
        wake: Condvar::new(),
        build: Mutex::new(Build {
            tree,
            ids: Vec::new(),
            denied: 0,
        }),
        progress,
        mode: AtomicU8::new(first_mode),
        cluster,
        owners: opts.owners.then(|| Mutex::new(HashMap::new())),
    };
    if shared.owners.is_some() {
        let mut w = Worker::new(&shared);
        let mut nul = root_path.clone();
        nul.push(0);
        let idx = w.owner_of(&nul);
        let mut b = shared.build.lock().unwrap();
        if let Some(id) = w.tree_owner(&mut b.tree, idx) {
            b.tree.set_owner(root_node, id);
        }
    }

    let threads = match opts.threads {
        0 => default_threads(),
        n => n.min(64),
    };
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let _quiet = ffi::QuietErrors::new();
                Worker::new(&shared).run();
            });
        }
    });

    if progress.cancel.load(Ordering::Relaxed) {
        return Err(CANCELLED.into());
    }
    let Build {
        mut tree,
        mut ids,
        denied,
    } = shared.build.into_inner().unwrap();

    // Hard links. The directory listing has no link count, so the only way
    // to see that two names are the same file is to compare file ids. All
    // (id, node) pairs were collected in one flat vector (16 bytes per file,
    // no hashing, freed right here); sorting it puts the names of one file
    // next to each other. The first name (lowest node) keeps the sizes, the
    // others become HARDLINK entries of size 0. Name-surrogate reparse points
    // are never followed, so every id comes from the same volume and equal
    // ids really mean the same file.
    ids.sort_unstable();
    for pair in ids.windows(2) {
        if pair[0].0 == pair[1].0 {
            tree.mark_hardlink(pair[1].1);
        }
    }
    drop(ids);
    tree.aggregate();
    // The number of files is not known in advance, so the vectors grew by
    // doubling; the tree lives as long as the window shows it.
    tree.shrink_to_fit();
    Ok(WalkOutput { tree, denied })
}

fn open_dir(path: &[u16]) -> Result<Handle, u32> {
    let mut nul = Vec::with_capacity(path.len() + 1);
    nul.extend_from_slice(path);
    nul.push(0);
    Handle::open(
        &nul,
        ffi::FILE_LIST_DIRECTORY,
        ffi::FILE_FLAG_BACKUP_SEMANTICS,
    )
}

/// Tree flags for an entry, and whether it is a directory to descend into.
fn classify(attrs: u32, reparse_tag: u32) -> (u16, bool) {
    let dir = attrs & ffi::FILE_ATTRIBUTE_DIRECTORY != 0;
    // Junctions, symbolic links, mount points: another name for something
    // that is (or will be) counted elsewhere. Cloud placeholders and other
    // non-surrogate reparse points are ordinary files and folders.
    let surrogate = attrs & ffi::FILE_ATTRIBUTE_REPARSE_POINT != 0
        && reparse_tag & ffi::REPARSE_NAME_SURROGATE != 0;
    let mut f = 0u16;
    if dir {
        f |= flags::DIR;
    }
    if surrogate {
        f |= flags::REPARSE;
    }
    if attrs & ffi::FILE_ATTRIBUTE_COMPRESSED != 0 {
        f |= flags::COMPRESSED;
    }
    if attrs & ffi::FILE_ATTRIBUTE_SPARSE_FILE != 0 {
        f |= flags::SPARSE;
    }
    if attrs & ffi::FILE_ATTRIBUTE_HIDDEN != 0 {
        f |= flags::HIDDEN;
    }
    if attrs & ffi::FILE_ATTRIBUTE_SYSTEM != 0 {
        f |= flags::SYSTEM;
    }
    if !dir && attrs & ffi::OFFLINE_MASK != 0 {
        f |= flags::OFFLINE;
    }
    (f, dir && !surrogate)
}

fn mtime_of(filetime: i64) -> i64 {
    if filetime <= 0 {
        0
    } else {
        filetime_to_unix(filetime as u64)
    }
}

fn is_dot_name(name: &[u16]) -> bool {
    const DOT: u16 = b'.' as u16;
    name == [DOT] || name == [DOT, DOT]
}

/// Marks the queue as stopped if a worker dies, so the others do not wait forever.
struct ActiveGuard<'a, 'b>(&'a Shared<'b>);

impl Drop for ActiveGuard<'_, '_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Ok(mut q) = self.0.queue.lock() {
                q.stop = true;
            }
            self.0.wake.notify_all();
        }
    }
}

struct Worker<'a, 'b> {
    shared: &'a Shared<'b>,
    /// 8-aligned buffer for the bulk reads.
    buf: Vec<u64>,
    entries: Vec<Entry>,
    names: Vec<u16>,
    /// Scratch for full paths (find pattern, owner lookups).
    scratch: Vec<u16>,
    kids: Vec<Work>,
    dirs_seen: u32,
    owner_by_sid: HashMap<Vec<u8>, u32>,
    owner_names: Vec<Arc<str>>,
    owner_tree_ids: Vec<Option<u16>>,
}

impl<'a, 'b> Worker<'a, 'b> {
    fn new(shared: &'a Shared<'b>) -> Self {
        Worker {
            shared,
            buf: Vec::new(),
            entries: Vec::new(),
            names: Vec::new(),
            scratch: Vec::new(),
            kids: Vec::new(),
            dirs_seen: 0,
            owner_by_sid: HashMap::new(),
            owner_names: Vec::new(),
            owner_tree_ids: Vec::new(),
        }
    }

    fn cancelled(&self) -> bool {
        self.shared.progress.cancel.load(Ordering::Relaxed)
    }

    fn run(&mut self) {
        let shared = self.shared;
        let _guard = ActiveGuard(shared);
        self.buf = vec![0u64; DIR_BUFFER_BYTES / 8];
        loop {
            let work = {
                let mut q = shared.queue.lock().unwrap();
                loop {
                    if q.stop {
                        return;
                    }
                    if self.cancelled() {
                        q.stop = true;
                        shared.wake.notify_all();
                        return;
                    }
                    if let Some(w) = q.stack.pop() {
                        q.active += 1;
                        break w;
                    }
                    if q.active == 0 {
                        q.stop = true;
                        shared.wake.notify_all();
                        return;
                    }
                    q = shared.wake.wait(q).unwrap();
                }
            };
            self.read_directory(&work);
            let mut q = shared.queue.lock().unwrap();
            q.active -= 1;
            let pushed = self.kids.len();
            q.stack.append(&mut self.kids);
            drop(q);
            match pushed {
                // Nothing new: wake everyone only so that they can notice the end.
                0 => shared.wake.notify_all(),
                1 => shared.wake.notify_one(),
                _ => shared.wake.notify_all(),
            }
        }
    }

    /// Reads one directory and adds its entries to the tree; sub-directories
    /// to visit end up in `self.kids`.
    fn read_directory(&mut self, work: &Work) {
        let shared = self.shared;
        self.entries.clear();
        self.names.clear();
        self.dirs_seen += 1;
        if self.dirs_seen % 64 == 1 {
            if let Ok(mut cur) = shared.progress.current.lock() {
                *cur = display_path(&work.path);
            }
        }

        let mut complete = true;
        let mut listed = false;
        if shared.mode.load(Ordering::Relaxed) != MODE_FIND {
            match open_dir(&work.path) {
                Ok(handle) => loop {
                    let mode = shared.mode.load(Ordering::Relaxed);
                    if mode == MODE_FIND {
                        break;
                    }
                    match self.list_bulk(&handle, mode) {
                        Bulk::Done => listed = true,
                        Bulk::Failed => {
                            listed = true;
                            complete = false;
                        }
                        Bulk::Unsupported => {
                            // Nothing was read yet: try the next way.
                            let next = if mode == MODE_EXTD {
                                MODE_BOTH
                            } else {
                                MODE_FIND
                            };
                            shared.mode.fetch_max(next, Ordering::Relaxed);
                            self.entries.clear();
                            self.names.clear();
                            continue;
                        }
                    }
                    break;
                },
                Err(_) => {
                    listed = true;
                    complete = false;
                }
            }
        }
        if !listed {
            complete = self.list_find(&work.path);
        }
        if self.cancelled() {
            return;
        }
        if shared.owners.is_some() {
            self.resolve_owners(&work.path);
        }

        let (mut files, mut dirs, mut bytes) = (0u64, 0u64, 0u64);
        let mut descend: Vec<(NodeId, u32)> = Vec::new();
        {
            let mut guard = shared.build.lock().unwrap();
            let b = &mut *guard;
            if !complete {
                b.tree.set_flag(work.node, flags::DENIED);
                b.denied += 1;
            }
            for (i, e) in self.entries.iter().enumerate() {
                let name = &self.names[e.name_off as usize..][..e.name_len as usize];
                let node = b
                    .tree
                    .add_utf16(work.node, name, e.flags, e.size, e.alloc, e.mtime);
                if e.flags & flags::DIR != 0 {
                    dirs += 1;
                } else {
                    files += 1;
                    bytes += e.size;
                    if e.id != 0 && e.id != u64::MAX && e.flags & flags::REPARSE == 0 {
                        b.ids.push((e.id, node));
                    }
                }
                if e.descend {
                    descend.push((node, i as u32));
                }
                if e.owner != u32::MAX {
                    let slot = &mut self.owner_tree_ids[e.owner as usize];
                    let id = match *slot {
                        Some(id) => id,
                        None => {
                            let id = b.tree.intern_owner(&self.owner_names[e.owner as usize]);
                            *slot = Some(id);
                            id
                        }
                    };
                    b.tree.set_owner(node, id);
                }
            }
        }
        let p = shared.progress;
        p.files.fetch_add(files, Ordering::Relaxed);
        p.dirs.fetch_add(dirs, Ordering::Relaxed);
        p.bytes.fetch_add(bytes, Ordering::Relaxed);

        for (node, i) in descend {
            let e = &self.entries[i as usize];
            let name = &self.names[e.name_off as usize..][..e.name_len as usize];
            let mut path = Vec::with_capacity(work.path.len() + name.len() + 1);
            path.extend_from_slice(&work.path);
            path.extend_from_slice(name);
            path.push(BACKSLASH);
            self.kids.push(Work { node, path });
        }
    }

    fn push_entry(&mut self, name: &[u16], attrs: u32, tag: u32, e: RawEntry) {
        if name.is_empty() || is_dot_name(name) || name.len() > u16::MAX as usize {
            return;
        }
        let (f, descend) = classify(attrs, tag);
        let name_off = self.names.len() as u32;
        self.names.extend_from_slice(name);
        self.entries.push(Entry {
            size: e.size,
            alloc: e.alloc,
            mtime: mtime_of(e.write_time),
            id: e.id,
            name_off,
            name_len: name.len() as u16,
            flags: f,
            descend,
            owner: u32::MAX,
        });
    }

    /// The fast path: bulk reads of `FILE_ID_EXTD_DIR_INFO` or
    /// `FILE_ID_BOTH_DIR_INFO` records.
    fn list_bulk(&mut self, handle: &Handle, mode: u8) -> Bulk {
        // The two layouts are identical up to and including EaSize.
        const NEXT: usize = 0;
        const WRITE_TIME: usize = 24;
        const END_OF_FILE: usize = 40;
        const ALLOCATION: usize = 48;
        const ATTRIBUTES: usize = 56;
        const NAME_BYTES: usize = 60;
        // (information class, reparse tag, file id, name)
        let (class, tag_off, id_off, name_off) = if mode == MODE_EXTD {
            // EaSize 64, ReparsePointTag 68, 128-bit FileId 72, FileName 88
            (ffi::FILE_ID_EXTD_DIRECTORY_INFO, 68, 72, 88)
        } else {
            // EaSize 64 (the reparse tag for reparse points), ShortName 70,
            // 64-bit FileId 96, FileName 104
            (ffi::FILE_ID_BOTH_DIRECTORY_INFO, 64, 96, 104)
        };

        let mut buf = std::mem::take(&mut self.buf);
        let bytes = buf.len() * 8;
        let mut first = true;
        let result = loop {
            if self.cancelled() {
                break Bulk::Done;
            }
            let ok = unsafe {
                ffi::GetFileInformationByHandleEx(
                    handle.0,
                    class,
                    buf.as_mut_ptr() as *mut c_void,
                    bytes as u32,
                )
            };
            if ok == 0 {
                let code = unsafe { ffi::GetLastError() };
                break match code {
                    ffi::ERROR_NO_MORE_FILES => Bulk::Done,
                    // An empty root directory has not even "." and "..".
                    ffi::ERROR_FILE_NOT_FOUND if first => Bulk::Done,
                    ffi::ERROR_INVALID_FUNCTION
                    | ffi::ERROR_NOT_SUPPORTED
                    | ffi::ERROR_INVALID_PARAMETER
                    | ffi::ERROR_INVALID_LEVEL
                        if first =>
                    {
                        Bulk::Unsupported
                    }
                    _ => Bulk::Failed,
                };
            }
            first = false;
            // SAFETY: `buf` is a live allocation of `bytes` bytes.
            let data = unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, bytes) };
            let mut off = 0usize;
            loop {
                if off + name_off > bytes {
                    break;
                }
                let rec = &data[off..];
                let next = le_u32(rec, NEXT) as usize;
                let name_bytes = le_u32(rec, NAME_BYTES) as usize;
                if off + name_off + name_bytes > bytes {
                    break;
                }
                let attrs = le_u32(rec, ATTRIBUTES);
                let tag = if attrs & ffi::FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    le_u32(rec, tag_off)
                } else {
                    0
                };
                // A 128-bit id that does not fit into 64 bits (ReFS) is not
                // used for hard link detection.
                let id = if mode == MODE_EXTD && le_i64(rec, id_off + 8) != 0 {
                    0
                } else {
                    le_i64(rec, id_off) as u64
                };
                if !off.is_multiple_of(8) {
                    break; // never produced by Windows; keeps the cast below aligned
                }
                // SAFETY: the buffer is 8-aligned, this record starts at a
                // multiple of 8 and the name offset is even, so the name is aligned for
                // u16; its end was checked against the buffer above.
                let name = unsafe {
                    std::slice::from_raw_parts(
                        data.as_ptr().add(off + name_off) as *const u16,
                        name_bytes / 2,
                    )
                };
                self.push_entry(
                    name,
                    attrs,
                    tag,
                    RawEntry {
                        size: le_i64(rec, END_OF_FILE).max(0) as u64,
                        alloc: le_i64(rec, ALLOCATION).max(0) as u64,
                        write_time: le_i64(rec, WRITE_TIME),
                        id,
                    },
                );
                if next == 0 {
                    break;
                }
                off += next;
            }
        };
        self.buf = buf;
        result
    }

    /// The compatible path (FAT, exFAT, some network shares): FindFirstFileEx
    /// with the large-fetch flag. Returns false if the directory could not be
    /// read (completely).
    fn list_find(&mut self, dir: &[u16]) -> bool {
        let shared = self.shared;
        let mut pattern = std::mem::take(&mut self.scratch);
        pattern.clear();
        pattern.extend_from_slice(dir);
        pattern.push(b'*' as u16);
        pattern.push(0);
        // SAFETY: plain data, any bit pattern is valid.
        let mut data: ffi::WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        let handle = unsafe {
            ffi::FindFirstFileExW(
                pattern.as_ptr(),
                ffi::FIND_EX_INFO_BASIC,
                &mut data,
                ffi::FIND_EX_SEARCH_NAME_MATCH,
                std::ptr::null_mut(),
                ffi::FIND_FIRST_EX_LARGE_FETCH,
            )
        };
        if handle == ffi::INVALID_HANDLE_VALUE {
            let code = unsafe { ffi::GetLastError() };
            self.scratch = pattern;
            // "File not found" is how an empty root directory answers.
            return code == ffi::ERROR_FILE_NOT_FOUND;
        }
        let mut complete = true;
        loop {
            let len = data
                .cFileName
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(data.cFileName.len());
            let name = &data.cFileName[..len];
            let attrs = data.dwFileAttributes;
            let tag = if attrs & ffi::FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                data.dwReserved0
            } else {
                0
            };
            let size = (data.nFileSizeHigh as u64) << 32 | data.nFileSizeLow as u64;
            let is_dir = attrs & ffi::FILE_ATTRIBUTE_DIRECTORY != 0;
            let mut alloc = if is_dir {
                0
            } else if shared.cluster > 0 {
                size.div_ceil(shared.cluster).saturating_mul(shared.cluster)
            } else {
                size
            };
            if !is_dir
                && attrs & (ffi::FILE_ATTRIBUTE_COMPRESSED | ffi::FILE_ATTRIBUTE_SPARSE_FILE) != 0
                && !is_dot_name(name)
            {
                // Only these files can occupy less than their size; ask.
                pattern.clear();
                pattern.extend_from_slice(dir);
                pattern.extend_from_slice(name);
                pattern.push(0);
                let mut high = 0u32;
                let low = unsafe {
                    ffi::SetLastError(0);
                    ffi::GetCompressedFileSizeW(pattern.as_ptr(), &mut high)
                };
                if low != u32::MAX || unsafe { ffi::GetLastError() } == 0 {
                    alloc = (high as u64) << 32 | low as u64;
                }
            }
            let ft = &data.ftLastWriteTime;
            let write_time = ((ft[1] as u64) << 32 | ft[0] as u64) as i64;
            self.push_entry(
                name,
                attrs,
                tag,
                RawEntry {
                    size: if is_dir { 0 } else { size },
                    alloc,
                    write_time,
                    id: 0,
                },
            );
            if self.cancelled() {
                break;
            }
            if unsafe { ffi::FindNextFileW(handle, &mut data) } == 0 {
                complete = unsafe { ffi::GetLastError() } == ffi::ERROR_NO_MORE_FILES;
                break;
            }
        }
        unsafe {
            ffi::FindClose(handle);
        }
        self.scratch = pattern;
        complete
    }

    /// Looks up the owner of every entry of the directory just read.
    fn resolve_owners(&mut self, dir: &[u16]) {
        let mut path = std::mem::take(&mut self.scratch);
        for i in 0..self.entries.len() {
            if i.is_multiple_of(256) && self.cancelled() {
                break;
            }
            let e = &self.entries[i];
            if e.flags & flags::REPARSE != 0 {
                continue; // would report the owner of the target
            }
            path.clear();
            path.extend_from_slice(dir);
            path.extend_from_slice(&self.names[e.name_off as usize..][..e.name_len as usize]);
            path.push(0);
            self.entries[i].owner = self.owner_of(&path);
        }
        self.scratch = path;
    }

    /// The index (in this worker's owner list) of the owner of a file, or
    /// `u32::MAX`. `path` is NUL-terminated.
    fn owner_of(&mut self, path: &[u16]) -> u32 {
        let Some(sid) = owner_sid(path) else {
            return u32::MAX;
        };
        if let Some(&idx) = self.owner_by_sid.get(&sid) {
            return idx;
        }
        // One name lookup per SID for the whole scan: the lookup can involve
        // the network (domain accounts), so it is shared between the workers.
        let name = match &self.shared.owners {
            Some(cache) => {
                let mut cache = cache.lock().unwrap();
                match cache.get(&sid) {
                    Some(n) => n.clone(),
                    None => {
                        let n: Arc<str> = account_name(&sid).into();
                        cache.insert(sid.clone(), n.clone());
                        n
                    }
                }
            }
            None => return u32::MAX,
        };
        let idx = self.owner_names.len() as u32;
        self.owner_names.push(name);
        self.owner_tree_ids.push(None);
        self.owner_by_sid.insert(sid, idx);
        idx
    }

    /// The tree's id for one of this worker's owners.
    fn tree_owner(&mut self, tree: &mut Tree, idx: u32) -> Option<u16> {
        let name = self.owner_names.get(idx as usize)?;
        let id = tree.intern_owner(name);
        self.owner_tree_ids[idx as usize] = Some(id);
        Some(id)
    }
}

enum Bulk {
    Done,
    /// The volume does not know this information class.
    Unsupported,
    /// Reading stopped with an error; what was read so far is kept.
    Failed,
}

struct RawEntry {
    size: u64,
    alloc: u64,
    write_time: i64,
    id: u64,
}

#[inline]
fn le_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

#[inline]
fn le_i64(b: &[u8], off: usize) -> i64 {
    i64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}

/// `\\?\C:\dir\` as the user knows it: `C:\dir`.
fn display_path(path: &[u16]) -> String {
    let s = String::from_utf16_lossy(path);
    normalize_root(&s)
}

/// The owner SID (raw bytes) of a file or folder. `path` is NUL-terminated.
fn owner_sid(path: &[u16]) -> Option<Vec<u8>> {
    let mut sid: *mut c_void = std::ptr::null_mut();
    let mut descriptor: *mut c_void = std::ptr::null_mut();
    let code = unsafe {
        ffi::GetNamedSecurityInfoW(
            path.as_ptr(),
            ffi::SE_FILE_OBJECT,
            ffi::OWNER_SECURITY_INFORMATION,
            &mut sid,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    if code != 0 {
        return None;
    }
    let mut out = None;
    // SAFETY: on success `sid` points into `descriptor`, which we free below.
    unsafe {
        if !sid.is_null() && ffi::IsValidSid(sid) != 0 {
            let len = ffi::GetLengthSid(sid) as usize;
            out = Some(std::slice::from_raw_parts(sid as *const u8, len).to_vec());
        }
        if !descriptor.is_null() {
            ffi::LocalFree(descriptor);
        }
    }
    out
}

/// `DOMAIN\name` for a SID; the `S-1-5-...` text when there is no such account.
pub(crate) fn account_name(sid: &[u8]) -> String {
    let mut name = [0u16; 257];
    let mut domain = [0u16; 257];
    let (mut name_len, mut domain_len) = (name.len() as u32, domain.len() as u32);
    let mut sid_use = 0i32;
    let ok = unsafe {
        ffi::LookupAccountSidW(
            std::ptr::null(),
            sid.as_ptr() as *const c_void,
            name.as_mut_ptr(),
            &mut name_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut sid_use,
        )
    };
    if ok != 0 {
        let name = String::from_utf16_lossy(&name[..(name_len as usize).min(name.len())]);
        let domain = String::from_utf16_lossy(&domain[..(domain_len as usize).min(domain.len())]);
        return if domain.is_empty() {
            name
        } else {
            format!("{domain}\\{name}")
        };
    }
    let mut text: *mut u16 = std::ptr::null_mut();
    let ok = unsafe { ffi::ConvertSidToStringSidW(sid.as_ptr() as *const c_void, &mut text) };
    if ok == 0 || text.is_null() {
        return String::new();
    }
    // SAFETY: a NUL-terminated string allocated by Windows; freed below.
    unsafe {
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        ffi::LocalFree(text as *mut c_void);
        s
    }
}

/// Does this path exist, and is it a folder? `Err` carries the Windows error text.
pub(crate) fn check_folder(root: &str) -> Result<(), String> {
    let _quiet = ffi::QuietErrors::new();
    let path = wide(&long_path(root));
    match Handle::open(&path, 0, ffi::FILE_FLAG_BACKUP_SEMANTICS) {
        Ok(_) => {}
        Err(code) => {
            return Err(format!(
                "Could not open \"{root}\": {}",
                ffi::error_text(code).trim_end_matches('.')
            ))
        }
    }
    match std::fs::metadata(long_path(root)) {
        Ok(m) if !m.is_dir() => Err(format!("\"{root}\" is not a folder.")),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::NONE;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};

    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            h: isize,
            code: u32,
            input: *const c_void,
            input_len: u32,
            output: *mut c_void,
            output_len: u32,
            returned: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }

    /// A temp folder that is removed again, also when the test fails.
    struct TempTree {
        dir: PathBuf,
        junction: Option<PathBuf>,
    }

    impl TempTree {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("spaceforge-scan-test-{}-{tag}", std::process::id()));
            let _ = std::fs::remove_dir_all(long(&dir));
            std::fs::create_dir_all(&dir).unwrap();
            TempTree {
                dir,
                junction: None,
            }
        }
        fn path(&self) -> String {
            self.dir.to_string_lossy().into_owned()
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            // Remove the junction itself first so that nothing ever follows it.
            if let Some(j) = &self.junction {
                let _ = std::fs::remove_dir(j);
            }
            let _ = std::fs::remove_dir_all(long(&self.dir));
        }
    }

    fn long(p: &Path) -> PathBuf {
        PathBuf::from(long_path(&p.to_string_lossy()))
    }

    fn find(tree: &Tree, root: NodeId, rel: &str) -> Option<NodeId> {
        let mut cur = root;
        for part in rel.split('\\') {
            cur = tree.children(cur).find(|&c| tree.name(c) == part)?;
        }
        Some(cur)
    }

    const LONG_A: &str = "a-very-long-folder-name-that-helps-to-get-past-the-old-path-limit-of-two-hundred-and-sixty-characters";
    const LONG_FILE: &str = "long.txt";

    struct Fixture {
        temp: TempTree,
        has_junction: bool,
        compressed: bool,
        hard_link: bool,
    }

    /// Layout (sizes in bytes):
    /// ```text
    /// a.txt 1000, b.bin 5000, ünï cödé.TXT 7, empty\
    /// sub\c.log 300, sub\deep\d.dat 70000, sub\link.bin -> b.bin (hard link)
    /// <100 chars>\<100 chars>\<100 chars>\long.txt 11
    /// junction -> sub (if it can be made), zeros.dat 262144 compressed (if possible)
    /// ```
    fn fixture(tag: &str) -> Fixture {
        let temp = TempTree::new(tag);
        let d = temp.dir.clone();
        std::fs::write(d.join("a.txt"), vec![1u8; 1000]).unwrap();
        std::fs::write(d.join("b.bin"), vec![2u8; 5000]).unwrap();
        std::fs::write(d.join("ünï cödé.TXT"), b"unicode").unwrap();
        std::fs::create_dir(d.join("empty")).unwrap();
        std::fs::create_dir_all(d.join("sub").join("deep")).unwrap();
        std::fs::write(d.join("sub").join("c.log"), vec![3u8; 300]).unwrap();
        std::fs::write(d.join("sub").join("deep").join("d.dat"), vec![4u8; 70_000]).unwrap();
        let hard_link = std::fs::hard_link(d.join("b.bin"), d.join("sub").join("link.bin")).is_ok();

        let deep = long(&d).join(LONG_A).join(LONG_A).join(LONG_A);
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(deep.join(LONG_FILE), b"hello world").unwrap();
        assert!(deep.join(LONG_FILE).to_string_lossy().len() > 300);

        let junction = d.join("junction");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&junction)
            .arg(d.join("sub"))
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        let has_junction = made && junction.exists();
        let mut temp = temp;
        if has_junction {
            temp.junction = Some(junction);
        }

        // An NTFS-compressed file full of zeros takes (almost) no space.
        let mut compressed = false;
        if let Ok(f) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(d.join("zeros.dat"))
        {
            const FSCTL_SET_COMPRESSION: u32 = 0x0009_C040;
            let format = 1u16; // COMPRESSION_FORMAT_DEFAULT
            let mut returned = 0u32;
            let ok = unsafe {
                DeviceIoControl(
                    f.as_raw_handle() as isize,
                    FSCTL_SET_COMPRESSION,
                    &format as *const u16 as *const c_void,
                    2,
                    std::ptr::null_mut(),
                    0,
                    &mut returned,
                    std::ptr::null_mut(),
                )
            };
            compressed = ok != 0;
            use std::io::Write;
            (&f).write_all(&vec![0u8; 262_144]).unwrap();
            f.sync_all().unwrap();
        }
        Fixture {
            temp,
            has_junction,
            compressed,
            hard_link,
        }
    }

    fn check(fx: &Fixture, out: &WalkOutput, bulk: bool) {
        let t = &out.tree;
        assert_eq!(out.denied, 0);
        let roots = t.roots();
        assert_eq!(roots.len(), 1);
        let root = roots[0];
        assert_eq!(t.name(root), normalize_root(&fx.temp.path()));
        assert!(t.node(root).has(flags::ROOT) && t.node(root).is_dir());
        // Every parent comes before its children.
        for (i, n) in t.nodes().iter().enumerate().skip(1) {
            assert!((n.parent as usize) < i);
        }

        let size = |rel: &str| {
            let id = find(t, root, rel).unwrap_or_else(|| panic!("missing {rel}"));
            t.node(id).size
        };
        assert_eq!(size("a.txt"), 1000);
        assert_eq!(size("sub\\c.log"), 300);
        assert_eq!(size("sub\\deep\\d.dat"), 70_000);
        assert_eq!(size("sub\\deep"), 70_000);
        assert_eq!(size("ünï cödé.TXT"), 7);
        let uni = find(t, root, "ünï cödé.TXT").unwrap();
        assert_eq!(t.ext_name(t.node(uni).ext), "txt");
        let empty = find(t, root, "empty").unwrap();
        assert!(t.node(empty).is_dir());
        assert_eq!(t.node(empty).first_child, NONE);
        let long_rel = format!("{LONG_A}\\{LONG_A}\\{LONG_A}\\{LONG_FILE}");
        assert_eq!(size(&long_rel), 11);
        assert!(t.path(find(t, root, &long_rel).unwrap()).len() > 300);

        let d = find(t, root, "sub\\deep\\d.dat").unwrap();
        assert!(t.node(d).alloc >= 70_000 && t.node(d).alloc < 70_000 + 65_536 * 2);
        assert!(t.node(d).mtime > 1_600_000_000);
        assert_eq!(t.node(d).owner, 0);

        let mut files = 6u32; // a, b, unicode, c, d, long
        let mut bytes = 1000 + 5000 + 7 + 300 + 70_000 + 11u64;
        let b = find(t, root, "b.bin").unwrap();
        if fx.hard_link {
            let link = find(t, root, "sub\\link.bin").unwrap();
            if bulk {
                // One of the two names carries the file, the other is a link.
                let (nb, nl) = (t.node(b), t.node(link));
                assert!(nb.has(flags::HARDLINK) != nl.has(flags::HARDLINK));
                assert_eq!(nb.size + nl.size, 5000);
                assert_eq!(nb.files + nl.files, 1);
            } else {
                // No file ids in the compatible mode: both names count.
                files += 1;
                bytes += 5000;
            }
        } else {
            assert_eq!(t.node(b).size, 5000);
        }
        let mut dirs = 6u32; // empty, sub, deep, 3 long ones
        if fx.has_junction {
            let j = find(t, root, "junction").unwrap();
            assert!(t.node(j).has(flags::REPARSE) && t.node(j).is_dir());
            assert_eq!(t.node(j).first_child, NONE, "junctions are never followed");
            assert_eq!(t.node(j).size, 0);
            dirs += 1;
        }
        if let Some(z) = find(t, root, "zeros.dat") {
            files += 1;
            bytes += 262_144;
            assert_eq!(t.node(z).size, 262_144);
            if fx.compressed {
                assert!(t.node(z).has(flags::COMPRESSED));
                assert!(
                    t.node(z).alloc < 262_144,
                    "compressed zeros take {} bytes",
                    t.node(z).alloc
                );
            }
        }
        assert_eq!(t.node(root).files, files);
        assert_eq!(t.node(root).dirs, dirs);
        assert_eq!(t.node(root).size, bytes);
        assert!(t.node(root).alloc > 0);
    }

    #[test]
    fn walk_reads_a_known_tree() {
        let fx = fixture("walk");
        for threads in [1, 4] {
            let progress = Progress::default();
            let opts = ScanOptions {
                threads,
                ..Default::default()
            };
            let out = walk(&fx.temp.path(), &opts, &progress).unwrap();
            check(&fx, &out, true);
            let p_files = progress.files.load(Ordering::Relaxed);
            let extra = fx.hard_link as u64; // progress counts names
            assert_eq!(
                p_files,
                out.tree.node(crate::tree::ROOT).files as u64 + extra
            );
            assert_eq!(
                progress.dirs.load(Ordering::Relaxed),
                out.tree.node(out.tree.roots()[0]).dirs as u64
            );
            assert!(!progress.current.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn walk_compatible_mode_gives_the_same_tree() {
        let fx = fixture("find");
        let progress = Progress::default();
        let opts = ScanOptions::default();
        let out = walk_impl(&fx.temp.path(), &opts, &progress, MODE_FIND).unwrap();
        check(&fx, &out, false);
        // The second-choice information class gives exactly the first one's result.
        let out = walk_impl(&fx.temp.path(), &opts, &Progress::default(), MODE_BOTH).unwrap();
        check(&fx, &out, true);
    }

    #[test]
    fn walk_resolves_owners_on_request() {
        let fx = fixture("owners");
        let progress = Progress::default();
        let opts = ScanOptions {
            owners: true,
            ..Default::default()
        };
        let out = walk(&fx.temp.path(), &opts, &progress).unwrap();
        let t = &out.tree;
        let root = t.roots()[0];
        let a = find(t, root, "a.txt").unwrap();
        let owner = t.owner_name(t.node(a).owner);
        assert!(!owner.is_empty(), "files we just made have an owner");
        assert!(t.node(root).owner != 0);
        let deep = find(t, root, "sub\\deep").unwrap();
        assert!(t.node(deep).owner != 0);
        assert!(t.owner_count() >= 2);
        // Sizes are unaffected.
        assert_eq!(t.node(a).size, 1000);
    }

    #[test]
    fn walk_can_be_cancelled() {
        let fx = fixture("cancel");
        let progress = Progress::default();
        progress.cancel.store(true, Ordering::Relaxed);
        let err = walk(&fx.temp.path(), &ScanOptions::default(), &progress)
            .err()
            .unwrap();
        assert_eq!(err, CANCELLED);
    }

    #[test]
    fn walk_reports_a_missing_folder() {
        let missing = std::env::temp_dir().join(format!(
            "spaceforge-scan-test-{}-does-not-exist",
            std::process::id()
        ));
        let err = walk(
            &missing.to_string_lossy(),
            &ScanOptions::default(),
            &Progress::default(),
        )
        .err()
        .unwrap();
        assert!(err.starts_with("Could not open"), "{err}");
        assert!(check_folder(&missing.to_string_lossy()).is_err());
    }

    #[test]
    fn classification() {
        use ffi::*;
        assert_eq!(classify(FILE_ATTRIBUTE_DIRECTORY, 0), (flags::DIR, true));
        // Junction and symlink: kept, never entered.
        let rp = FILE_ATTRIBUTE_REPARSE_POINT;
        assert_eq!(
            classify(FILE_ATTRIBUTE_DIRECTORY | rp, 0xA000_0003),
            (flags::DIR | flags::REPARSE, false)
        );
        assert_eq!(classify(rp, 0xA000_000C), (flags::REPARSE, false));
        // A cloud folder and a WOF-compressed file are ordinary.
        assert_eq!(
            classify(FILE_ATTRIBUTE_DIRECTORY | rp, 0x9000_001A),
            (flags::DIR, true)
        );
        assert_eq!(classify(rp, 0x8000_0017), (0, false));
        assert_eq!(
            classify(
                FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_COMPRESSED,
                0
            ),
            (flags::HIDDEN | flags::SYSTEM | flags::COMPRESSED, false)
        );
        for a in [
            FILE_ATTRIBUTE_OFFLINE,
            FILE_ATTRIBUTE_RECALL_ON_OPEN,
            FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
        ] {
            assert_eq!(
                classify(a | FILE_ATTRIBUTE_SPARSE_FILE, 0),
                (flags::OFFLINE | flags::SPARSE, false)
            );
        }
        assert!(is_dot_name(&[46]) && is_dot_name(&[46, 46]) && !is_dot_name(&[46, 46, 46]));
        assert_eq!(mtime_of(0), 0);
        assert_eq!(mtime_of(116_444_736_000_000_000 + 10_000_000), 1);
    }
}
