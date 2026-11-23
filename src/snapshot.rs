//! Saving a scan to a file and comparing two scans.
//!
//! # File format (version 1, little endian)
//!
//! ```text
//! magic        8 bytes  "SFSNAP" 0x1A 0x0A
//! version      u32
//! header_len   u32      at most 1 MiB
//! header       created i64, files u64, dirs u64, size u64, alloc u64,
//!              nodes u64, label (u32 length + UTF-8),
//!              root count u32, each root (u32 length + UTF-8)
//! header_crc   u32      CRC-32 of the header bytes
//! body         one raw deflate stream until the end of the file
//! ```
//!
//! The inflated body is a sequence of variable-length integers (7 bits per
//! byte, low bits first):
//!
//! ```text
//! owner count, then each owner name (length + UTF-8); owner n is id n + 1
//! per node, parents before children:
//!     distance to the parent (own index - parent index; the virtual root is index 0)
//!     flags
//!     size, size on disk          (files only)
//!     modified time               (zigzag)
//!     owner id                    (0 = unknown)
//!     name (length + UTF-8)
//! CRC-32 of everything before it  (4 plain bytes)
//! ```
//!
//! Folder totals and extensions are not stored: they are recomputed on load.

use crate::analysis::cmp_ignore_case;
use crate::tree::{flags, Node, NodeId, Tree, NONE, ROOT};
use flate2::bufread::DeflateDecoder;
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use std::cmp::Ordering;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::Path;

/// File extension of snapshot files (without the dot).
pub const EXTENSION: &str = "sfsnap";

const MAGIC: [u8; 8] = *b"SFSNAP\x1a\n";
const VERSION: u32 = 1;
const MAX_HEADER: usize = 1 << 20;
const MAX_LABEL: usize = 1024;
/// Deflate level: nearly as small as the default (about 4 % larger) and well over twice as fast.
const LEVEL: u32 = 3;
const MAX_NAME: usize = u16::MAX as usize;
/// Deflate cannot expand by more than about 1032 times and a node needs at
/// least 5 bytes, so a file of `n` bytes holds fewer than `n * 210` nodes.
const MAX_NODES_PER_BYTE: u64 = 210;

const NOT_A_SNAPSHOT: &str = "This file is not a SpaceForge snapshot.";
const DAMAGED: &str = "The snapshot file is damaged or incomplete.";

/// What a snapshot file says about itself (readable without loading the tree).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SnapshotMeta {
    /// When it was saved, Unix seconds.
    pub created: i64,
    /// Free text chosen by the user; may be empty.
    pub label: String,
    /// The scan roots it contains (`C:\`, `D:\Projects`).
    pub roots: Vec<String>,
    pub files: u64,
    pub dirs: u64,
    pub size: u64,
    pub alloc: u64,
}

// ------------------------------------------------------------------ writing

/// Buffers the body, keeps its checksum and hands it to the compressor.
struct Out<W: Write> {
    w: W,
    buf: Vec<u8>,
    crc: Crc,
}

impl<W: Write> Out<W> {
    fn new(w: W) -> Self {
        Out {
            w,
            buf: Vec::with_capacity(1 << 16),
            crc: Crc::new(),
        }
    }

    fn flush_buf(&mut self) -> std::io::Result<()> {
        self.crc.update(&self.buf);
        self.w.write_all(&self.buf)?;
        self.buf.clear();
        Ok(())
    }

    #[inline]
    fn room(&mut self, need: usize) -> std::io::Result<()> {
        if self.buf.len() + need > (1 << 16) {
            self.flush_buf()?;
        }
        Ok(())
    }

    #[inline]
    fn varint(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.buf.push(v as u8 | 0x80);
            v >>= 7;
        }
        self.buf.push(v as u8);
    }

    fn text(&mut self, s: &str) -> std::io::Result<()> {
        self.room(10 + s.len())?;
        self.varint(s.len() as u64);
        self.buf.extend_from_slice(s.as_bytes());
        Ok(())
    }

    /// Writes the checksum and returns the underlying writer.
    fn finish(mut self) -> std::io::Result<W> {
        self.flush_buf()?;
        let sum = self.crc.sum();
        self.w.write_all(&sum.to_le_bytes())?;
        Ok(self.w)
    }
}

#[inline]
fn zigzag(v: i64) -> u64 {
    ((v << 1) ^ (v >> 63)) as u64
}

#[inline]
fn unzigzag(v: u64) -> i64 {
    (v >> 1) as i64 ^ -((v & 1) as i64)
}

fn encode_header(meta: &SnapshotMeta, nodes: u64) -> Vec<u8> {
    let mut h = Vec::with_capacity(128);
    h.extend_from_slice(&meta.created.to_le_bytes());
    h.extend_from_slice(&meta.files.to_le_bytes());
    h.extend_from_slice(&meta.dirs.to_le_bytes());
    h.extend_from_slice(&meta.size.to_le_bytes());
    h.extend_from_slice(&meta.alloc.to_le_bytes());
    h.extend_from_slice(&nodes.to_le_bytes());
    h.extend_from_slice(&(meta.label.len() as u32).to_le_bytes());
    h.extend_from_slice(meta.label.as_bytes());
    h.extend_from_slice(&(meta.roots.len() as u32).to_le_bytes());
    for r in &meta.roots {
        h.extend_from_slice(&(r.len() as u32).to_le_bytes());
        h.extend_from_slice(r.as_bytes());
    }
    h
}

/// Size and size on disk as they are stored: nothing for folders (their
/// totals are recomputed) and for the extra names of hard-linked files.
#[inline]
fn stored_sizes(n: &Node) -> (u64, u64) {
    if n.flags & (flags::DIR | flags::HARDLINK) != 0 {
        (0, 0)
    } else {
        (n.size, n.alloc)
    }
}

/// Writes the whole tree (live nodes only) to `path`.
///
/// The file is written next to `path` under a temporary name and renamed
/// when complete, so a failed save never damages an existing snapshot.
pub fn save(tree: &Tree, path: &Path, label: &str, created: i64) -> Result<SnapshotMeta, String> {
    save_filtered(tree, None, path, label, created)
}

/// Like [`save`] for one scan root only: the other scans in the tree are left out.
pub fn save_root(
    tree: &Tree,
    root: NodeId,
    path: &Path,
    label: &str,
    created: i64,
) -> Result<SnapshotMeta, String> {
    if !tree.is_live(root) || tree.node(root).parent != ROOT {
        return Err("That scan is no longer in the view.".into());
    }
    save_filtered(tree, Some(root), path, label, created)
}

fn save_filtered(
    tree: &Tree,
    only: Option<NodeId>,
    path: &Path,
    label: &str,
    created: i64,
) -> Result<SnapshotMeta, String> {
    let nodes = tree.nodes();
    // New, gap-free index of every live node (parents keep a smaller index).
    let mut remap = vec![NONE; nodes.len()];
    let mut meta = SnapshotMeta {
        created,
        label: truncate_label(label),
        ..Default::default()
    };
    let mut count: u64 = 0;
    if let Some(first) = remap.first_mut() {
        *first = 0;
    }
    for (i, n) in nodes.iter().enumerate().skip(1) {
        if n.is_dead() || remap.get(n.parent as usize).copied().unwrap_or(NONE) == NONE {
            continue;
        }
        if n.parent == ROOT && only.is_some_and(|r| r as usize != i) {
            continue;
        }
        count += 1;
        remap[i] = count as u32;
        let (size, alloc) = stored_sizes(n);
        if n.is_dir() {
            meta.dirs += 1;
        } else if !n.has(flags::HARDLINK) {
            meta.files += 1;
        }
        meta.size = meta.size.saturating_add(size);
        meta.alloc = meta.alloc.saturating_add(alloc);
    }
    meta.roots = tree
        .roots()
        .iter()
        .filter(|&&r| only.is_none_or(|o| o == r))
        .map(|&r| tree.path(r))
        .collect();
    let header = encode_header(&meta, count);
    if header.len() > MAX_HEADER {
        return Err("There are too many scan roots to save in one snapshot.".into());
    }

    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".part");
    let tmp = std::path::PathBuf::from(tmp);
    let fail = |e: std::io::Error| format!("Could not write \"{}\": {e}", path.display());
    let write_all = || -> std::io::Result<()> {
        let mut file = BufWriter::with_capacity(1 << 16, File::create(&tmp)?);
        file.write_all(&MAGIC)?;
        file.write_all(&VERSION.to_le_bytes())?;
        file.write_all(&(header.len() as u32).to_le_bytes())?;
        file.write_all(&header)?;
        let mut crc = Crc::new();
        crc.update(&header);
        file.write_all(&crc.sum().to_le_bytes())?;

        let mut out = Out::new(DeflateEncoder::new(file, Compression::new(LEVEL)));
        let owners = tree.owner_count().max(1) - 1;
        out.varint(owners as u64);
        for id in 1..=owners {
            out.text(tree.owner_name(id as u16))?;
        }
        for (i, n) in nodes.iter().enumerate().skip(1) {
            let index = remap[i];
            if index == NONE {
                continue;
            }
            let name = tree.name(i as NodeId);
            out.room(64 + name.len())?;
            out.varint((index - remap[n.parent as usize]) as u64);
            out.varint((n.flags & !flags::DEAD) as u64);
            if !n.is_dir() {
                let (size, alloc) = stored_sizes(n);
                out.varint(size);
                out.varint(alloc);
            }
            out.varint(zigzag(n.mtime));
            out.varint(if (n.owner as usize) <= owners {
                n.owner as u64
            } else {
                0
            });
            out.varint(name.len() as u64);
            out.buf.extend_from_slice(name.as_bytes());
        }
        let mut file = out.finish()?.finish()?;
        file.flush()?;
        drop(file);
        std::fs::rename(&tmp, path)
    };
    match write_all() {
        Ok(()) => Ok(meta),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(fail(e))
        }
    }
}

fn truncate_label(label: &str) -> String {
    let label = label.trim();
    let mut end = label.len().min(MAX_LABEL);
    while !label.is_char_boundary(end) {
        end -= 1;
    }
    label[..end].to_string()
}

// ------------------------------------------------------------------ reading

/// A bounds-checked reader over the header bytes.
struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.data.len());
        let end = end.ok_or_else(|| DAMAGED.to_string())?;
        let s = &self.data[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32, String> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Result<u64, String> {
        let b = self.take(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(b);
        Ok(u64::from_le_bytes(a))
    }
    fn text(&mut self) -> Result<String, String> {
        let len = self.u32()? as usize;
        let bytes = self.take(len)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| DAMAGED.to_string())
    }
}

fn read_exact(r: &mut impl Read, buf: &mut [u8], short: &str) -> Result<(), String> {
    r.read_exact(buf).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            short.to_string()
        } else {
            format!("Could not read the snapshot: {e}")
        }
    })
}

/// Reads and checks everything in front of the compressed body. Returns the
/// meta data and the number of nodes the body holds.
fn read_header(r: &mut impl Read) -> Result<(SnapshotMeta, u64), String> {
    let mut fixed = [0u8; 16];
    read_exact(r, &mut fixed, NOT_A_SNAPSHOT)?;
    if fixed[..8] != MAGIC {
        return Err(NOT_A_SNAPSHOT.into());
    }
    let version = u32::from_le_bytes([fixed[8], fixed[9], fixed[10], fixed[11]]);
    if version != VERSION {
        return Err(format!(
            "This snapshot has format version {version}, which this version of SpaceForge cannot read."
        ));
    }
    let len = u32::from_le_bytes([fixed[12], fixed[13], fixed[14], fixed[15]]) as usize;
    if !(52..=MAX_HEADER).contains(&len) {
        return Err(DAMAGED.into());
    }
    let mut header = vec![0u8; len];
    read_exact(r, &mut header, DAMAGED)?;
    let mut stored = [0u8; 4];
    read_exact(r, &mut stored, DAMAGED)?;
    let mut crc = Crc::new();
    crc.update(&header);
    if crc.sum() != u32::from_le_bytes(stored) {
        return Err(DAMAGED.into());
    }
    let mut c = Cursor {
        data: &header,
        pos: 0,
    };
    let mut meta = SnapshotMeta {
        created: c.u64()? as i64,
        files: c.u64()?,
        dirs: c.u64()?,
        size: c.u64()?,
        alloc: c.u64()?,
        ..Default::default()
    };
    let nodes = c.u64()?;
    meta.label = c.text()?;
    let roots = c.u32()? as usize;
    // Every root needs at least its length field.
    if roots > (len - c.pos) / 4 {
        return Err(DAMAGED.into());
    }
    for _ in 0..roots {
        meta.roots.push(c.text()?);
    }
    if c.pos != len {
        return Err(DAMAGED.into());
    }
    Ok((meta, nodes))
}

fn open(path: &Path) -> Result<(BufReader<File>, u64), String> {
    let file =
        File::open(path).map_err(|e| format!("Could not open \"{}\": {e}", path.display()))?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    Ok((BufReader::with_capacity(1 << 16, file), len))
}

/// Reads just the header of a snapshot file.
pub fn read_meta(path: &Path) -> Result<SnapshotMeta, String> {
    let (mut file, _) = open(path)?;
    read_header(&mut file).map(|(meta, _)| meta)
}

/// Reads the inflated body in blocks and keeps its checksum.
struct In<R: Read> {
    r: R,
    buf: Vec<u8>,
    pos: usize,
    len: usize,
    /// How much of `buf` is already part of `crc`.
    hashed: usize,
    crc: Crc,
}

impl<R: Read> In<R> {
    fn new(r: R) -> Self {
        In {
            r,
            buf: vec![0u8; 1 << 16],
            pos: 0,
            len: 0,
            hashed: 0,
            crc: Crc::new(),
        }
    }

    /// Fetches the next block; `Ok(false)` at the end of the stream.
    fn fill(&mut self) -> Result<bool, String> {
        self.crc.update(&self.buf[self.hashed..self.len]);
        self.pos = 0;
        self.len = 0;
        self.hashed = 0;
        loop {
            match self.r.read(&mut self.buf) {
                Ok(0) => return Ok(false),
                Ok(n) => {
                    self.len = n;
                    return Ok(true);
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => return Err(DAMAGED.into()),
            }
        }
    }

    #[inline]
    fn byte(&mut self) -> Result<u8, String> {
        if self.pos == self.len && !self.fill()? {
            return Err(DAMAGED.into());
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(b)
    }

    #[inline]
    fn varint(&mut self) -> Result<u64, String> {
        let mut v = 0u64;
        let mut shift = 0u32;
        loop {
            let b = self.byte()?;
            if shift == 63 && b > 1 {
                return Err(DAMAGED.into());
            }
            v |= ((b & 0x7f) as u64) << shift;
            if b & 0x80 == 0 {
                return Ok(v);
            }
            shift += 7;
            if shift > 63 {
                return Err(DAMAGED.into());
            }
        }
    }

    /// Reads `n` bytes of text into `out` (replacing its content).
    fn text(&mut self, n: usize, out: &mut Vec<u8>) -> Result<(), String> {
        out.clear();
        while out.len() < n {
            if self.pos == self.len && !self.fill()? {
                return Err(DAMAGED.into());
            }
            let take = (n - out.len()).min(self.len - self.pos);
            out.extend_from_slice(&self.buf[self.pos..self.pos + take]);
            self.pos += take;
        }
        Ok(())
    }

    /// Checksum of everything consumed so far.
    fn checksum(&mut self) -> u32 {
        self.crc.update(&self.buf[self.hashed..self.pos]);
        self.hashed = self.pos;
        self.crc.sum()
    }
}

/// Loads a snapshot back into a tree (aggregated, ready to show or compare).
pub fn load(path: &Path) -> Result<(SnapshotMeta, Tree), String> {
    let (mut file, file_len) = open(path)?;
    let (meta, count) = read_header(&mut file)?;
    if count >= (NONE - 2) as u64 || count > file_len.saturating_mul(MAX_NODES_PER_BYTE) {
        return Err(DAMAGED.into());
    }
    let mut input = In::new(DeflateDecoder::new(file));
    let mut text = Vec::new();

    let owner_count = input.varint()?;
    if owner_count >= u16::MAX as u64 {
        return Err(DAMAGED.into());
    }
    // Reserve by what the file can plausibly hold, not by what it claims.
    let mut tree = Tree::with_capacity((count.min(file_len.max(1024))) as usize);
    let mut owners: Vec<u16> = Vec::with_capacity(owner_count as usize + 1);
    owners.push(0);
    for _ in 0..owner_count {
        let len = input.varint()?;
        if len > MAX_NAME as u64 {
            return Err(DAMAGED.into());
        }
        input.text(len as usize, &mut text)?;
        let name = std::str::from_utf8(&text).map_err(|_| DAMAGED.to_string())?;
        owners.push(tree.intern_owner(name));
    }

    let (mut size_sum, mut alloc_sum, mut name_bytes) = (0u64, 0u64, 0u64);
    for index in 1..=count {
        let back = input.varint()?;
        if back == 0 || back > index {
            return Err(DAMAGED.into());
        }
        let parent = (index - back) as NodeId;
        if !tree.node(parent).is_dir() {
            return Err(DAMAGED.into());
        }
        let raw_flags = input.varint()?;
        if raw_flags > u16::MAX as u64 {
            return Err(DAMAGED.into());
        }
        let node_flags = raw_flags as u16 & !flags::DEAD;
        let (mut size, mut alloc) = (0, 0);
        if node_flags & flags::DIR == 0 {
            size = input.varint()?;
            alloc = input.varint()?;
            // Folder totals are plain sums: refuse numbers that cannot be added up.
            size_sum = size_sum.checked_add(size).ok_or(DAMAGED)?;
            alloc_sum = alloc_sum.checked_add(alloc).ok_or(DAMAGED)?;
        }
        let mtime = unzigzag(input.varint()?);
        let owner = input.varint()?;
        let owner = *owners.get(owner as usize).ok_or(DAMAGED)?;
        let len = input.varint()?;
        name_bytes += len;
        if len > MAX_NAME as u64 || name_bytes >= (u32::MAX - 1) as u64 {
            return Err(DAMAGED.into());
        }
        input.text(len as usize, &mut text)?;
        let name = std::str::from_utf8(&text).map_err(|_| DAMAGED.to_string())?;
        let id = tree.add(parent, name, node_flags, size, alloc, mtime);
        if owner != 0 {
            tree.set_owner(id, owner);
        }
    }
    let computed = input.checksum();
    let mut stored = [0u8; 4];
    for b in &mut stored {
        *b = input.byte()?;
    }
    if computed != u32::from_le_bytes(stored) {
        return Err(DAMAGED.into());
    }
    // The compressed stream must end here, and end properly.
    if input.pos != input.len || input.fill()? {
        return Err(DAMAGED.into());
    }
    tree.aggregate();
    let total = tree.node(ROOT);
    if total.files as u64 != meta.files
        || total.dirs as u64 != meta.dirs
        || total.size != meta.size
        || total.alloc != meta.alloc
    {
        return Err(DAMAGED.into());
    }
    Ok((meta, tree))
}

// ---------------------------------------------------------------- comparing

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    /// Present in both with a different size or file count.
    Grew,
    Shrank,
    /// Only in the newer scan.
    Added,
    /// Only in the older scan.
    Removed,
    /// Same totals. Kept for the virtual root and the scan roots, and for a
    /// folder whose contents changed without changing its totals (say, a
    /// file inside was replaced by another of the same size).
    Same,
}

impl Change {
    pub fn label(self) -> &'static str {
        match self {
            Change::Grew => "Grew",
            Change::Shrank => "Shrank",
            Change::Added => "Added",
            Change::Removed => "Removed",
            Change::Same => "Same",
        }
    }
}

/// One changed file or folder.
#[derive(Clone, Debug, PartialEq)]
pub struct DiffNode {
    pub name: String,
    pub is_dir: bool,
    pub change: Change,
    pub old_size: u64,
    pub new_size: u64,
    pub old_alloc: u64,
    pub new_alloc: u64,
    pub old_files: u32,
    pub new_files: u32,
    /// Index of the folder this entry is in (0 for scan roots and for the
    /// virtual root itself).
    pub parent: u32,
    /// Indices of changed children, largest absolute change first.
    pub children: Vec<u32>,
}

impl DiffNode {
    /// Growth in bytes (negative when it shrank).
    pub fn delta(&self) -> i64 {
        self.new_size as i64 - self.old_size as i64
    }
    pub fn delta_alloc(&self) -> i64 {
        self.new_alloc as i64 - self.old_alloc as i64
    }
    pub fn delta_files(&self) -> i64 {
        self.new_files as i64 - self.old_files as i64
    }

    fn new(name: &str, old: Option<&Node>, new: Option<&Node>, parent: u32) -> DiffNode {
        let any = new.or(old);
        let mut d = DiffNode {
            name: name.to_string(),
            is_dir: any.is_some_and(|n| n.is_dir()),
            change: Change::Same,
            old_size: old.map_or(0, |n| n.size),
            new_size: new.map_or(0, |n| n.size),
            old_alloc: old.map_or(0, |n| n.alloc),
            new_alloc: new.map_or(0, |n| n.alloc),
            old_files: old.map_or(0, |n| n.files),
            new_files: new.map_or(0, |n| n.files),
            parent,
            children: Vec::new(),
        };
        d.change = match (old.is_some(), new.is_some()) {
            (false, true) => Change::Added,
            (true, false) => Change::Removed,
            _ => {
                let order = d
                    .delta()
                    .cmp(&0)
                    .then(d.delta_alloc().cmp(&0))
                    .then(d.delta_files().cmp(&0));
                match order {
                    Ordering::Greater => Change::Grew,
                    Ordering::Less => Change::Shrank,
                    Ordering::Equal => Change::Same,
                }
            }
        };
        d
    }

    fn totals_differ(&self) -> bool {
        self.old_size != self.new_size
            || self.old_alloc != self.new_alloc
            || self.old_files != self.new_files
    }
}

/// The differences between two scans as a tree that only contains what
/// changed. Node 0 is the virtual root.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Diff {
    pub nodes: Vec<DiffNode>,
}

impl Diff {
    /// Full path of a diff node.
    pub fn path(&self, index: u32) -> String {
        let mut chain = Vec::new();
        let mut cur = index as usize;
        while cur != 0 && cur < self.nodes.len() {
            chain.push(cur);
            let parent = self.nodes[cur].parent as usize;
            if parent >= cur {
                break;
            }
            cur = parent;
        }
        let mut out = String::new();
        for &i in chain.iter().rev() {
            if !out.is_empty() && !out.ends_with('\\') {
                out.push('\\');
            }
            out.push_str(&self.nodes[i].name);
        }
        out
    }

    /// The `n` entries with the largest growth (`grew = true`) or the largest
    /// shrinkage. `folders` picks folders or files. Scan roots and the
    /// virtual root are not listed.
    pub fn top(&self, n: usize, grew: bool, folders: bool) -> Vec<u32> {
        let mut v: Vec<u32> = (1..self.nodes.len() as u32)
            .filter(|&i| {
                let d = &self.nodes[i as usize];
                d.parent != 0
                    && d.is_dir == folders
                    && if grew { d.delta() > 0 } else { d.delta() < 0 }
            })
            .collect();
        let key = |i: u32| self.nodes[i as usize].delta().unsigned_abs();
        v.sort_unstable_by(|&a, &b| key(b).cmp(&key(a)).then(a.cmp(&b)));
        v.truncate(n);
        v
    }

    /// Does the diff list any difference at all?
    pub fn is_unchanged(&self) -> bool {
        self.nodes
            .iter()
            .all(|d| d.change == Change::Same && d.children.is_empty() || d.parent == 0)
            && self.nodes.iter().all(|d| d.change == Change::Same)
    }
}

/// The children of one folder in a fixed order: by name ignoring case, then
/// folders after files, then by id.
fn sorted_children(tree: &Tree, id: NodeId) -> Vec<NodeId> {
    if id == NONE {
        return Vec::new();
    }
    let mut v: Vec<NodeId> = tree.children(id).collect();
    v.sort_unstable_by(|&a, &b| child_order(tree, a, tree, b).then(a.cmp(&b)));
    v
}

fn child_order(ta: &Tree, a: NodeId, tb: &Tree, b: NodeId) -> Ordering {
    cmp_ignore_case(ta.name(a), tb.name(b)).then(ta.node(a).is_dir().cmp(&tb.node(b).is_dir()))
}

/// Matches the children of two folders by name (ignoring case) and kind.
/// `NONE` stands for "not there".
fn pair_children(old: &Tree, o: NodeId, new: &Tree, n: NodeId) -> Vec<(NodeId, NodeId)> {
    // Two scans of an unchanged folder list it in the same order: no sorting then.
    {
        let (mut a, mut b) = (old.children(o), new.children(n));
        let mut pairs = Vec::new();
        loop {
            match (a.next(), b.next()) {
                (None, None) => return pairs,
                (Some(x), Some(y)) if child_order(old, x, new, y) == Ordering::Equal => {
                    pairs.push((x, y));
                }
                _ => break,
            }
        }
    }
    let (a, b) = (sorted_children(old, o), sorted_children(new, n));
    let mut pairs = Vec::with_capacity(a.len().max(b.len()));
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        match child_order(old, a[i], new, b[j]) {
            Ordering::Equal => {
                pairs.push((a[i], b[j]));
                i += 1;
                j += 1;
            }
            Ordering::Less => {
                pairs.push((a[i], NONE));
                i += 1;
            }
            Ordering::Greater => {
                pairs.push((NONE, b[j]));
                j += 1;
            }
        }
    }
    pairs.extend(a[i..].iter().map(|&x| (x, NONE)));
    pairs.extend(b[j..].iter().map(|&y| (NONE, y)));
    pairs
}

fn sort_diff_children(nodes: &mut [DiffNode], index: usize) {
    let mut children = std::mem::take(&mut nodes[index].children);
    children.sort_by(|&a, &b| {
        let (x, y) = (&nodes[a as usize], &nodes[b as usize]);
        y.delta()
            .unsigned_abs()
            .cmp(&x.delta().unsigned_abs())
            .then(
                y.delta_alloc()
                    .unsigned_abs()
                    .cmp(&x.delta_alloc().unsigned_abs()),
            )
            .then_with(|| cmp_ignore_case(&x.name, &y.name))
            .then(a.cmp(&b))
    });
    nodes[index].children = children;
}

/// Compares two scans. Roots are matched by path and children by name,
/// ignoring case; unchanged subtrees are left out.
///
/// A folder that exists on one side only is a single entry with its totals.
/// A file and a folder of the same name are different things: one was
/// removed and the other added.
pub fn compare(old: &Tree, new: &Tree) -> Diff {
    let pairs = pair_children(old, ROOT, new, ROOT);
    compare_pairs(old, new, pairs, *old.node(ROOT), *new.node(ROOT))
}

/// Compares only the scan roots that both sides contain.
///
/// This is the right question when a snapshot is held against the scan in
/// the window: a drive that is in one of them only was not scanned that
/// time, which is not the same as having appeared or gone away. Fails when
/// the two have no scan root in common.
pub fn compare_common(old: &Tree, new: &Tree) -> Result<Diff, String> {
    let pairs: Vec<(NodeId, NodeId)> = pair_children(old, ROOT, new, ROOT)
        .into_iter()
        .filter(|&(o, n)| o != NONE && n != NONE)
        .collect();
    if pairs.is_empty() {
        let list = |t: &Tree| {
            let v: Vec<String> = t.roots().iter().map(|&r| t.path(r)).collect();
            if v.is_empty() {
                "nothing".to_string()
            } else {
                v.join(", ")
            }
        };
        return Err(format!(
            "Nothing to compare: the snapshot holds {} and the current scan holds {}. Scan the same drive or folder again first.",
            list(old),
            list(new)
        ));
    }
    // Totals of the virtual root: the shared roots only.
    let sum = |t: &Tree, pick: fn(&(NodeId, NodeId)) -> NodeId| {
        let mut total = *t.node(ROOT);
        (total.size, total.alloc, total.files, total.dirs) = (0, 0, 0, 0);
        for pair in &pairs {
            let n = t.node(pick(pair));
            total.size += n.size;
            total.alloc += n.alloc;
            total.files += n.files;
            total.dirs += n.dirs;
        }
        total
    };
    let (a, b) = (sum(old, |p| p.0), sum(new, |p| p.1));
    Ok(compare_pairs(old, new, pairs, a, b))
}

fn compare_pairs(
    old: &Tree,
    new: &Tree,
    pairs: Vec<(NodeId, NodeId)>,
    old_total: Node,
    new_total: Node,
) -> Diff {
    struct Frame {
        index: usize,
        pairs: Vec<(NodeId, NodeId)>,
        pos: usize,
    }
    let mut nodes = vec![DiffNode::new("", Some(&old_total), Some(&new_total), 0)];
    nodes[0].is_dir = true;
    let mut stack = vec![Frame {
        index: 0,
        pairs,
        pos: 0,
    }];
    while let Some(frame) = stack.last_mut() {
        let parent = frame.index;
        if let Some(&(o, n)) = frame.pairs.get(frame.pos) {
            frame.pos += 1;
            let index = nodes.len();
            if o == NONE || n == NONE {
                let d = if n == NONE {
                    DiffNode::new(old.name(o), Some(old.node(o)), None, parent as u32)
                } else {
                    DiffNode::new(new.name(n), None, Some(new.node(n)), parent as u32)
                };
                nodes.push(d);
                nodes[parent].children.push(index as u32);
                continue;
            }
            let (a, b) = (old.node(o), new.node(n));
            if a.is_dir() {
                nodes.push(DiffNode::new(new.name(n), Some(a), Some(b), parent as u32));
                stack.push(Frame {
                    index,
                    pairs: pair_children(old, o, new, n),
                    pos: 0,
                });
            } else if a.size != b.size || a.alloc != b.alloc {
                nodes.push(DiffNode::new(new.name(n), Some(a), Some(b), parent as u32));
                nodes[parent].children.push(index as u32);
            }
        } else {
            // Everything below this folder has been looked at.
            stack.pop();
            sort_diff_children(&mut nodes, parent);
            if parent == 0 {
                break;
            }
            let d = &nodes[parent];
            let up = d.parent as usize;
            if !d.children.is_empty() || d.totals_differ() || up == 0 {
                nodes[up].children.push(parent as u32);
            } else {
                // Unchanged: it is the last entry, and nothing refers to it yet.
                nodes.truncate(parent);
            }
        }
    }
    Diff { nodes }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// A fresh folder for one test; removed again when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(test: &str) -> TempDir {
            let dir = std::env::temp_dir()
                .join(format!("spaceforge-snapshot-{}-{test}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
        fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sample() -> Tree {
        let mut t = Tree::new();
        let c = t.add_root("C:\\", 0);
        let docs = t.add(c, "Docs", flags::DIR, 0, 0, 100);
        t.add(docs, "a.TXT", 0, 1000, 4096, 500);
        t.add(docs, "b.txt", flags::COMPRESSED, 3000, 1024, 900);
        let deep = t.add(docs, "Deep ünïcode", flags::DIR | flags::HIDDEN, 0, 0, 0);
        t.add(deep, "movie.mkv", flags::SPARSE, 1_000_000, 65_536, 700);
        t.add(
            deep,
            "second name.mkv",
            flags::HARDLINK,
            1_000_000,
            65_536,
            700,
        );
        t.add(deep, "before 1970.dat", 0, 5, 8, -86_400);
        t.add(
            deep,
            "huge.vhdx",
            0,
            1 << 45,
            (1 << 45) + 4096,
            1_900_000_000,
        );
        t.add(
            c,
            "pagefile.sys",
            flags::SYSTEM | flags::HIDDEN,
            5000,
            8192,
            50,
        );
        t.add(c, "Locked", flags::DIR | flags::DENIED, 0, 0, 0);
        t.add(c, "Link", flags::DIR | flags::REPARSE, 0, 0, 10);
        t.add(c, "cloud.docx", flags::OFFLINE, 777, 0, 20);
        let gone = t.add(c, "Gone", flags::DIR, 0, 0, 0);
        t.add(gone, "deleted.bin", 0, 99, 4096, 1);
        let d = t.add_root("D:\\Projects", 0);
        t.add(d, "x.rs", 0, 1, 4096, 1);
        t.add(d, "", 0, 2, 2, 2);
        let alex = t.intern_owner("PC\\alex");
        let sam = t.intern_owner("PC\\sam");
        let unused = t.intern_owner("PC\\nobody");
        assert_eq!(unused, 3);
        t.set_owner(docs, sam);
        for id in 1..t.len() as NodeId {
            if !t.node(id).is_dir() && id % 2 == 0 {
                t.set_owner(id, alex);
            }
        }
        t.aggregate();
        t.remove(gone);
        t
    }

    #[test]
    fn one_root_can_be_saved_on_its_own() {
        let dir = TempDir::new("one-root");
        let t = sample();
        let roots = t.roots();
        let d = roots
            .iter()
            .copied()
            .find(|&r| t.path(r) == "D:\\Projects")
            .unwrap();
        let path = dir.file("d.sfsnap");
        let meta = save_root(&t, d, &path, "auto", 42).unwrap();
        assert_eq!(meta.roots, vec!["D:\\Projects".to_string()]);
        assert_eq!((meta.files, meta.size), (2, 3));
        let (read, loaded) = load(&path).unwrap();
        assert_eq!(read, meta);
        assert_eq!(loaded.roots().len(), 1);
        assert_eq!(loaded.node(ROOT).size, t.node(d).size);
        // Held against the full scan, only that root is compared: no changes.
        let diff = compare_common(&loaded, &t).unwrap();
        assert!(diff.is_unchanged());
        assert_eq!(diff.nodes[0].old_size, 3);
        assert_eq!(diff.nodes[0].new_size, 3);
        // The plain comparison calls the other drive "added".
        let plain = compare(&loaded, &t);
        assert!(plain.nodes.iter().any(|n| n.change == Change::Added));
        // Not a scan root: refused.
        let inner = t.children(d).next().unwrap();
        assert!(save_root(&t, inner, &dir.file("x.sfsnap"), "", 1).is_err());
    }

    #[test]
    fn common_roots_only_and_nothing_in_common() {
        let old = sample();
        let mut new = Tree::new();
        let c = new.add_root("c:\\", 0);
        new.add(c, "fresh.bin", 0, 10, 4096, 5);
        let e = new.add_root("E:\\", 0);
        new.add(e, "elsewhere.bin", 0, 1 << 30, 1 << 30, 5);
        new.aggregate();
        let diff = compare_common(&old, &new).unwrap();
        // D:\Projects (old only) and E:\ (new only) are not part of it.
        let tops: Vec<&str> = diff.nodes[0]
            .children
            .iter()
            .map(|&i| diff.nodes[i as usize].name.as_str())
            .collect();
        assert_eq!(tops.len(), 1);
        assert!(tops[0].eq_ignore_ascii_case("C:\\"));
        assert_eq!(diff.nodes[0].new_size, 10);
        assert_eq!(diff.nodes[0].old_size, old.node(old.roots()[0]).size);
        assert!(!diff.nodes.iter().any(|n| n.name == "elsewhere.bin"));

        let mut other = Tree::new();
        other.add_root("Z:\\", 0);
        other.aggregate();
        let e = compare_common(&old, &other).unwrap_err();
        assert!(e.contains("Z:\\") && e.contains("D:\\Projects"), "{e}");
    }

    /// Everything that must survive a round trip, in a comparable form.
    fn describe(t: &Tree) -> Vec<String> {
        let mut v = Vec::new();
        t.walk(ROOT, |id, n| {
            v.push(format!(
                "{} | flags {:#x} size {} alloc {} mtime {} files {} dirs {} owner {:?} ext {:?}",
                t.path(id),
                n.flags,
                n.size,
                n.alloc,
                n.mtime,
                n.files,
                n.dirs,
                t.owner_name(n.owner),
                t.ext_name(n.ext)
            ));
        });
        v.sort();
        v
    }

    #[test]
    fn round_trip() {
        let dir = TempDir::new("round-trip");
        let path = dir.file("scan.sfsnap");
        let tree = sample();
        let meta = save(&tree, &path, "  before the cleanup  ", 1_750_000_000).unwrap();
        assert_eq!(meta.created, 1_750_000_000);
        assert_eq!(meta.label, "before the cleanup");
        assert_eq!(meta.roots, vec!["C:\\", "D:\\Projects"]);
        assert_eq!(meta.files, tree.node(ROOT).files as u64);
        assert_eq!(meta.dirs, tree.node(ROOT).dirs as u64);
        assert_eq!(meta.size, tree.node(ROOT).size);
        assert_eq!(meta.alloc, tree.node(ROOT).alloc);
        assert!(!dir.file("scan.sfsnap.part").exists());

        assert_eq!(read_meta(&path).unwrap(), meta);
        let (meta2, loaded) = load(&path).unwrap();
        assert_eq!(meta2, meta);
        assert_eq!(describe(&loaded), describe(&tree));
        // The removed folder is not in the file.
        assert_eq!(loaded.len(), tree.len() - 2);
        assert!(!describe(&loaded).iter().any(|l| l.contains("Gone")));
        // Children keep their order.
        let order = |t: &Tree| -> Vec<String> {
            let c = t.roots()[0];
            t.children(c).map(|i| t.name(i).to_string()).collect()
        };
        assert_eq!(order(&loaded), order(&tree));
        assert_eq!(loaded.roots().len(), 2);
        assert!(loaded.node(loaded.roots()[0]).has(flags::ROOT));

        // Saving again replaces the file; a loaded tree saves to the same bytes.
        let first = std::fs::read(&path).unwrap();
        save(&loaded, &path, "before the cleanup", 1_750_000_000).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), first);
    }

    #[test]
    fn empty_tree_and_long_labels() {
        let dir = TempDir::new("empty");
        let path = dir.file("empty.sfsnap");
        let label = "ä".repeat(2000);
        let meta = save(&Tree::new(), &path, &label, 0).unwrap();
        assert!(meta.label.len() <= MAX_LABEL && meta.label.chars().all(|c| c == 'ä'));
        assert!(meta.roots.is_empty());
        let (meta2, tree) = load(&path).unwrap();
        assert_eq!(meta2, meta);
        assert!(tree.is_empty());
        assert_eq!(tree.len(), 1);
    }

    #[test]
    fn errors_are_reported_not_thrown() {
        let dir = TempDir::new("errors");
        let missing = dir.file("nothing here.sfsnap");
        assert!(load(&missing).unwrap_err().contains("Could not open"));
        assert!(read_meta(&missing).is_err());
        // Saving into a folder that does not exist.
        let bad = dir.file("no such folder").join("x.sfsnap");
        assert!(save(&sample(), &bad, "", 0)
            .unwrap_err()
            .contains("Could not write"));

        let path = dir.file("x.sfsnap");
        for (content, what) in [
            (&b""[..], "empty"),
            (&b"SFSN"[..], "short"),
            (
                &b"This is a text file, not a snapshot at all.\r\n"[..],
                "text",
            ),
            (&[0u8; 4096][..], "zeros"),
            (&[0xffu8; 4096][..], "ones"),
        ] {
            std::fs::write(&path, content).unwrap();
            assert_eq!(load(&path).unwrap_err(), NOT_A_SNAPSHOT, "{what}");
            assert_eq!(read_meta(&path).unwrap_err(), NOT_A_SNAPSHOT, "{what}");
        }

        save(&sample(), &path, "label", 5).unwrap();
        let good = std::fs::read(&path).unwrap();
        // A newer format version.
        let mut newer = good.clone();
        newer[8] = 2;
        std::fs::write(&path, &newer).unwrap();
        assert!(load(&path).unwrap_err().contains("format version 2"));
        assert!(read_meta(&path).unwrap_err().contains("format version 2"));
        // A header that claims to be enormous.
        let mut huge = good.clone();
        huge[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        std::fs::write(&path, &huge).unwrap();
        assert_eq!(load(&path).unwrap_err(), DAMAGED);
        // Data after the end is ignored.
        let mut longer = good.clone();
        longer.extend_from_slice(b"trailing bytes");
        std::fs::write(&path, &longer).unwrap();
        assert_eq!(describe(&load(&path).unwrap().1), describe(&sample()));
    }

    #[test]
    fn truncated_and_flipped_files_never_panic() {
        let dir = TempDir::new("corrupt");
        let path = dir.file("x.sfsnap");
        let tree = sample();
        save(&tree, &path, "label", 5).unwrap();
        let good = std::fs::read(&path).unwrap();
        let want = describe(&tree);
        let header_end = 16 + u32::from_le_bytes([good[12], good[13], good[14], good[15]]) as usize;

        // Every possible truncation.
        for len in 0..good.len() {
            std::fs::write(&path, &good[..len]).unwrap();
            assert!(load(&path).is_err(), "truncated to {len} bytes");
            if len < header_end + 4 {
                assert!(read_meta(&path).is_err(), "header truncated to {len}");
            } else {
                assert!(read_meta(&path).is_ok());
            }
        }
        // Every byte damaged in three ways. A change either is detected or
        // (for bits the format does not use) leaves the content intact.
        let mut undetected = 0;
        for pos in 0..good.len() {
            for mask in [0x01u8, 0x80, 0xff] {
                let mut bad = good.clone();
                bad[pos] ^= mask;
                std::fs::write(&path, &bad).unwrap();
                match load(&path) {
                    Err(_) => {}
                    Ok((_, t)) => {
                        undetected += 1;
                        assert_eq!(describe(&t), want, "byte {pos} ^ {mask:#x}");
                    }
                }
                if pos < header_end + 4 {
                    assert!(read_meta(&path).is_err(), "header byte {pos} ^ {mask:#x}");
                }
            }
        }
        assert!(undetected < 6, "{undetected} harmless changes");
    }

    /// Builds a file by hand: a valid header in front of the given body.
    fn forge(dir: &TempDir, nodes: u64, files: u64, size: u64, body: &[u8]) -> PathBuf {
        let meta = SnapshotMeta {
            files,
            size,
            alloc: size,
            ..Default::default()
        };
        let header = encode_header(&meta, nodes);
        let mut crc = Crc::new();
        crc.update(&header);
        let mut bytes = MAGIC.to_vec();
        bytes.extend_from_slice(&VERSION.to_le_bytes());
        bytes.extend_from_slice(&(header.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&header);
        bytes.extend_from_slice(&crc.sum().to_le_bytes());
        let mut out = Out::new(DeflateEncoder::new(Vec::new(), Compression::new(6)));
        out.buf.extend_from_slice(body);
        bytes.extend_from_slice(&out.finish().unwrap().finish().unwrap());
        let path = dir.file("forged.sfsnap");
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn well_formed_nonsense_is_rejected() {
        let dir = TempDir::new("forged");
        // owners 0; node: parent distance 1, flags 0 (file), size 7, alloc 7, mtime 0, owner 0, name "a"
        let file_a = [0u8, 1, 0, 7, 7, 0, 0, 1, b'a'];
        assert!(load(&forge(&dir, 1, 1, 7, &file_a)).is_ok());
        // Totals in the header that do not match the content.
        assert_eq!(load(&forge(&dir, 1, 1, 8, &file_a)).unwrap_err(), DAMAGED);
        assert_eq!(load(&forge(&dir, 1, 2, 7, &file_a)).unwrap_err(), DAMAGED);
        // Fewer nodes than promised, and an absurd promise.
        assert_eq!(load(&forge(&dir, 2, 1, 7, &file_a)).unwrap_err(), DAMAGED);
        assert_eq!(
            load(&forge(&dir, u64::MAX, 1, 7, &file_a)).unwrap_err(),
            DAMAGED
        );
        assert_eq!(
            load(&forge(&dir, 4_000_000_000, 1, 7, &file_a)).unwrap_err(),
            DAMAGED
        );
        assert_eq!(
            load(&forge(&dir, 3_000_000, 1, 7, &file_a)).unwrap_err(),
            DAMAGED
        );
        // More nodes than promised: the checksum is not where it should be.
        assert_eq!(load(&forge(&dir, 0, 0, 0, &file_a)).unwrap_err(), DAMAGED);
        let bad_bodies: [&[u8]; 9] = [
            // Parent distance 0, and a parent before the virtual root.
            &[0, 0, 0, 7, 7, 0, 0, 1, b'a'],
            &[0, 2, 0, 7, 7, 0, 0, 1, b'a'],
            // An owner that is not in the table.
            &[0, 1, 0, 7, 7, 0, 5, 1, b'a'],
            // A name that is not UTF-8.
            &[0, 1, 0, 7, 7, 0, 0, 1, 0xff],
            // A name longer than the data.
            &[0, 1, 0, 7, 7, 0, 0, 200, 1, b'a'],
            // A name longer than any name can be.
            &[0, 1, 0, 7, 7, 0, 0, 0x80, 0x80, 0x80, 0x10, b'a'],
            // Flags that do not fit.
            &[0, 1, 0x80, 0x80, 0x04, 7, 7, 0, 0, 1, b'a'],
            // A number that never ends.
            &[
                0, 1, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            ],
            // An absurd number of owners.
            &[0xff, 0xff, 0x7f],
        ];
        for (i, body) in bad_bodies.iter().enumerate() {
            assert_eq!(
                load(&forge(&dir, 1, 1, 7, body)).unwrap_err(),
                DAMAGED,
                "body {i}"
            );
        }
        // A child of a file.
        let child_of_file = [0u8, 1, 0, 7, 7, 0, 0, 1, b'a', 1, 0, 0, 0, 0, 0, 1, b'b'];
        assert_eq!(
            load(&forge(&dir, 2, 2, 7, &child_of_file)).unwrap_err(),
            DAMAGED
        );
        // Sizes that overflow when added up.
        let mut overflow = vec![0u8];
        for name in *b"ab" {
            overflow.extend_from_slice(&[1, 0]);
            overflow.extend_from_slice(&[0xff; 9]);
            overflow.push(0x01);
            overflow.extend_from_slice(&[7, 0, 0, 1, name]);
            // The second file's parent is still the virtual root.
            overflow[1] = 1;
        }
        let second = overflow.len() / 2 + 1;
        overflow[second] = 2;
        assert_eq!(load(&forge(&dir, 2, 2, 7, &overflow)).unwrap_err(), DAMAGED);
    }

    #[test]
    fn numbers_survive_encoding() {
        for v in [0i64, 1, -1, 63, -64, 64, i64::MAX, i64::MIN, 1_700_000_000] {
            assert_eq!(unzigzag(zigzag(v)), v);
        }
        let values = [0u64, 1, 127, 128, 16_383, 16_384, u32::MAX as u64, u64::MAX];
        let mut out = Out::new(Vec::new());
        for &v in &values {
            out.varint(v);
        }
        let bytes = out.finish().unwrap();
        let mut input = In::new(&bytes[..]);
        for &v in &values {
            assert_eq!(input.varint().unwrap(), v);
        }
        let sum = input.checksum();
        let mut stored = [0u8; 4];
        for b in &mut stored {
            *b = input.byte().unwrap();
        }
        assert_eq!(sum, u32::from_le_bytes(stored));
        assert!(input.byte().is_err());
    }

    // ------------------------------------------------------------- compare

    fn older() -> Tree {
        let mut t = Tree::new();
        let c = t.add_root("C:\\", 0);
        let users = t.add(c, "Users", flags::DIR, 0, 0, 0);
        let alex = t.add(users, "alex", flags::DIR, 0, 0, 0);
        t.add(alex, "notes.txt", 0, 100, 4096, 1);
        t.add(alex, "video.mkv", 0, 9000, 12_288, 1);
        t.add(alex, "same.bin", 0, 500, 4096, 1);
        let cache = t.add(alex, "Cache", flags::DIR, 0, 0, 0);
        t.add(cache, "c1.tmp", 0, 700, 4096, 1);
        t.add(cache, "c2.tmp", 0, 300, 4096, 1);
        let quiet = t.add(c, "Quiet", flags::DIR, 0, 0, 0);
        let inner = t.add(quiet, "Inner", flags::DIR, 0, 0, 0);
        t.add(inner, "still.dat", 0, 4000, 4096, 1);
        t.add(quiet, "ReadMe.TXT", 0, 40, 4096, 1);
        let old_dir = t.add(c, "OldStuff", flags::DIR, 0, 0, 0);
        t.add(old_dir, "a.iso", 0, 50_000, 53_248, 1);
        t.add(old_dir, "b.iso", 0, 20_000, 20_480, 1);
        t.add(c, "swap.sys", 0, 8000, 8192, 1);
        t.add(c, "thing", 0, 10, 4096, 1);
        let e = t.add_root("E:\\Backup", 0);
        t.add(e, "full.zip", 0, 123_456, 126_976, 1);
        let f = t.add_root("F:\\", 0);
        t.add(f, "keep.txt", 0, 1, 4096, 1);
        t.aggregate();
        t
    }

    fn newer() -> Tree {
        let mut t = Tree::new();
        // Roots in another order and letter case.
        let f = t.add_root("f:\\", 0);
        t.add(f, "keep.txt", 0, 1, 4096, 1);
        let c = t.add_root("C:\\", 0);
        t.add(c, "swap.sys", 0, 6000, 8192, 2);
        // "thing" was a file and is a folder now.
        let thing = t.add(c, "thing", flags::DIR, 0, 0, 0);
        t.add(thing, "inside.txt", 0, 5, 4096, 2);
        let quiet = t.add(c, "QUIET", flags::DIR, 0, 0, 0);
        t.add(quiet, "readme.txt", 0, 40, 4096, 9);
        let inner = t.add(quiet, "inner", flags::DIR, 0, 0, 0);
        t.add(inner, "STILL.DAT", 0, 4000, 4096, 1);
        let users = t.add(c, "Users", flags::DIR, 0, 0, 0);
        let alex = t.add(users, "alex", flags::DIR, 0, 0, 0);
        let cache = t.add(alex, "Cache", flags::DIR, 0, 0, 0);
        // c1 was replaced by a file of the same size: the folder's totals stay.
        t.add(cache, "c9.tmp", 0, 700, 4096, 2);
        t.add(cache, "c2.tmp", 0, 300, 4096, 1);
        t.add(alex, "same.bin", 0, 500, 4096, 1);
        t.add(alex, "video.mkv", 0, 9000, 4096, 1);
        t.add(alex, "Notes.txt", 0, 2600, 4096, 2);
        t.add(alex, "download.zip", 0, 70_000, 73_728, 2);
        let fresh = t.add(alex, "Fresh", flags::DIR, 0, 0, 0);
        t.add(fresh, "one.jpg", 0, 1500, 4096, 2);
        t.add(fresh, "two.jpg", 0, 2500, 4096, 2);
        let g = t.add_root("G:\\New drive", 0);
        t.add(g, "photo.raw", 0, 30_000, 32_768, 2);
        t.aggregate();
        t
    }

    fn at(d: &Diff, path: &str) -> u32 {
        (0..d.nodes.len() as u32)
            .find(|&i| d.path(i) == path)
            .unwrap_or_else(|| panic!("{path} is not in the diff"))
    }

    fn has(d: &Diff, path: &str) -> bool {
        (0..d.nodes.len() as u32).any(|i| d.path(i) == path)
    }

    fn child_names(d: &Diff, index: u32) -> Vec<&str> {
        d.nodes[index as usize]
            .children
            .iter()
            .map(|&c| d.nodes[c as usize].name.as_str())
            .collect()
    }

    #[test]
    fn compare_finds_every_kind_of_change() {
        let (old, new) = (older(), newer());
        let d = compare(&old, &new);
        // The virtual root carries the grand totals.
        let root = &d.nodes[0];
        assert!(root.is_dir && root.name.is_empty() && root.parent == 0);
        assert_eq!(root.old_size, old.node(ROOT).size);
        assert_eq!(root.new_size, new.node(ROOT).size);
        assert_eq!(root.old_alloc, old.node(ROOT).alloc);
        assert_eq!(root.new_files, new.node(ROOT).files);
        assert_eq!(root.change, Change::Shrank);
        assert_eq!(d.path(0), "");

        // Scan roots: matched without case, added, removed, and kept when unchanged.
        assert_eq!(
            child_names(&d, 0),
            ["E:\\Backup", "G:\\New drive", "C:\\", "f:\\"]
        );
        let e = &d.nodes[at(&d, "E:\\Backup") as usize];
        assert_eq!(
            (e.change, e.old_size, e.new_size, e.old_files, e.new_files),
            (Change::Removed, 123_456, 0, 1, 0)
        );
        assert!(e.is_dir && e.children.is_empty());
        let g = &d.nodes[at(&d, "G:\\New drive") as usize];
        assert_eq!(
            (g.change, g.delta(), g.delta_files()),
            (Change::Added, 30_000, 1)
        );
        assert!(g.children.is_empty(), "added folders are not expanded");
        let f = &d.nodes[at(&d, "f:\\") as usize];
        assert_eq!(f.change, Change::Same);
        assert!(f.children.is_empty());

        // Files: grown, shrunk, smaller on disk only, added, removed.
        let notes = &d.nodes[at(&d, "C:\\Users\\alex\\Notes.txt") as usize];
        assert_eq!(
            (notes.change, notes.delta(), notes.is_dir),
            (Change::Grew, 2500, false)
        );
        let swap = &d.nodes[at(&d, "C:\\swap.sys") as usize];
        assert_eq!(
            (swap.change, swap.delta(), swap.delta_alloc()),
            (Change::Shrank, -2000, 0)
        );
        let video = &d.nodes[at(&d, "C:\\Users\\alex\\video.mkv") as usize];
        assert_eq!(
            (video.change, video.delta(), video.delta_alloc()),
            (Change::Shrank, 0, -8192)
        );
        let zip = &d.nodes[at(&d, "C:\\Users\\alex\\download.zip") as usize];
        assert_eq!(
            (zip.change, zip.old_size, zip.new_size),
            (Change::Added, 0, 70_000)
        );
        assert!(!has(&d, "C:\\Users\\alex\\same.bin"));

        // Folders: added and removed ones are single entries with their totals.
        let fresh = &d.nodes[at(&d, "C:\\Users\\alex\\Fresh") as usize];
        assert_eq!(
            (fresh.change, fresh.new_size, fresh.new_files, fresh.is_dir),
            (Change::Added, 4000, 2, true)
        );
        assert!(fresh.children.is_empty());
        assert!(!has(&d, "C:\\Users\\alex\\Fresh\\one.jpg"));
        let stuff = &d.nodes[at(&d, "C:\\OldStuff") as usize];
        assert_eq!(
            (stuff.change, stuff.delta(), stuff.delta_files()),
            (Change::Removed, -70_000, -2)
        );
        assert!(!has(&d, "C:\\OldStuff\\a.iso"));

        // A folder whose totals did not change but whose content did is kept as "same".
        let cache = at(&d, "C:\\Users\\alex\\Cache");
        assert_eq!(d.nodes[cache as usize].change, Change::Same);
        assert_eq!(d.nodes[cache as usize].delta(), 0);
        let mut in_cache = child_names(&d, cache);
        in_cache.sort();
        assert_eq!(in_cache, ["c1.tmp", "c9.tmp"]);
        assert_eq!(
            d.nodes[at(&d, "C:\\Users\\alex\\Cache\\c1.tmp") as usize].change,
            Change::Removed
        );

        // A subtree that only differs in letter case (and dates) is pruned completely.
        assert!(!d.nodes.iter().any(|n| n.name.eq_ignore_ascii_case("quiet")));
        assert!(!d
            .nodes
            .iter()
            .any(|n| n.name.eq_ignore_ascii_case("still.dat")));
        assert!(!d
            .nodes
            .iter()
            .any(|n| n.name.eq_ignore_ascii_case("readme.txt")));

        // A file replaced by a folder of the same name: one removed, one added.
        let things: Vec<(bool, Change)> = d
            .nodes
            .iter()
            .filter(|n| n.name == "thing")
            .map(|n| (n.is_dir, n.change))
            .collect();
        assert_eq!(things.len(), 2);
        assert!(things.contains(&(false, Change::Removed)));
        assert!(things.contains(&(true, Change::Added)));

        // Parents grow with their children, and children are sorted by |change|.
        let alex = at(&d, "C:\\Users\\alex");
        let a = &d.nodes[alex as usize];
        assert_eq!((a.change, a.delta()), (Change::Grew, 70_000 + 4000 + 2500));
        assert_eq!(
            child_names(&d, alex),
            ["download.zip", "Fresh", "Notes.txt", "video.mkv", "Cache"]
        );
        let c = at(&d, "C:\\");
        assert_eq!(
            child_names(&d, c),
            ["Users", "OldStuff", "swap.sys", "thing", "thing"]
        );
        assert_eq!(d.nodes[c as usize].delta(), 76_500 - 70_000 - 2000 - 10 + 5);

        // Every entry points to its parent, and every parent lists it once.
        for (i, n) in d.nodes.iter().enumerate().skip(1) {
            let parent = &d.nodes[n.parent as usize];
            assert!(parent.is_dir);
            assert_eq!(
                parent.children.iter().filter(|&&c| c as usize == i).count(),
                1,
                "{}",
                d.path(i as u32)
            );
            for w in n.children.windows(2) {
                let (x, y) = (&d.nodes[w[0] as usize], &d.nodes[w[1] as usize]);
                assert!(x.delta().unsigned_abs() >= y.delta().unsigned_abs());
            }
        }
        assert!(!d.is_unchanged());
    }

    #[test]
    fn top_growers_and_shrinkers() {
        let d = compare(&older(), &newer());
        let paths = |ids: Vec<u32>| -> Vec<String> { ids.iter().map(|&i| d.path(i)).collect() };
        assert_eq!(
            paths(d.top(10, true, true)),
            [
                "C:\\Users",
                "C:\\Users\\alex",
                "C:\\Users\\alex\\Fresh",
                "C:\\thing"
            ]
        );
        assert_eq!(
            paths(d.top(10, true, false)),
            [
                "C:\\Users\\alex\\download.zip",
                "C:\\Users\\alex\\Notes.txt",
                "C:\\Users\\alex\\Cache\\c9.tmp"
            ]
        );
        assert_eq!(paths(d.top(10, false, true)), ["C:\\OldStuff"]);
        assert_eq!(
            paths(d.top(10, false, false)),
            [
                "C:\\swap.sys",
                "C:\\Users\\alex\\Cache\\c1.tmp",
                "C:\\thing"
            ]
        );
        assert_eq!(
            paths(d.top(1, true, false)),
            ["C:\\Users\\alex\\download.zip"]
        );
        assert!(d.top(0, true, true).is_empty());
        // Scan roots are never listed even though one was added and one removed.
        for folders in [true, false] {
            for grew in [true, false] {
                assert!(d
                    .top(100, grew, folders)
                    .iter()
                    .all(|&i| d.nodes[i as usize].parent != 0));
            }
        }
    }

    #[test]
    fn identical_scans_have_nothing_to_show() {
        let t = older();
        let d = compare(&t, &t);
        // Only the virtual root and the three scan roots remain.
        assert_eq!(d.nodes.len(), 4);
        assert!(d.nodes.iter().all(|n| n.change == Change::Same));
        assert_eq!(d.nodes[0].children.len(), 3);
        assert!(d.is_unchanged());
        assert!(d.top(10, true, true).is_empty());
        // Empty against empty, and empty against something.
        let none = compare(&Tree::new(), &Tree::new());
        assert_eq!(none.nodes.len(), 1);
        assert!(none.is_unchanged());
        let all_new = compare(&Tree::new(), &t);
        assert_eq!(all_new.nodes.len(), 4);
        assert_eq!(all_new.nodes[0].change, Change::Grew);
        assert!(all_new.nodes[1..].iter().all(|n| n.change == Change::Added));
        let all_gone = compare(&t, &Tree::new());
        assert!(all_gone.nodes[1..]
            .iter()
            .all(|n| n.change == Change::Removed));
        assert_eq!(all_gone.nodes[0].delta(), -(t.node(ROOT).size as i64));
        // Out-of-range indices do not panic.
        assert_eq!(d.path(999), "");
    }

    #[test]
    fn compare_survives_a_save_and_load() {
        let dir = TempDir::new("compare");
        let (a, b) = (dir.file("a.sfsnap"), dir.file("b.sfsnap"));
        save(&older(), &a, "old", 1).unwrap();
        save(&newer(), &b, "new", 2).unwrap();
        let from_files = compare(&load(&a).unwrap().1, &load(&b).unwrap().1);
        assert_eq!(from_files, compare(&older(), &newer()));
    }

    #[test]
    fn duplicate_names_and_removed_nodes() {
        // Two entries that only differ in case (possible on case-sensitive folders).
        let build = |second: u64| {
            let mut t = Tree::new();
            let r = t.add_root("C:\\", 0);
            t.add(r, "Data", 0, 10, 10, 0);
            t.add(r, "DATA", 0, second, second, 0);
            let dead = t.add(r, "Temp", flags::DIR, 0, 0, 0);
            t.add(dead, "x", 0, 1000, 1000, 0);
            t.aggregate();
            (t, dead)
        };
        let (old, _) = build(20);
        let (mut new, dead) = build(20);
        assert!(compare(&old, &new).is_unchanged());
        // Removing a folder from the newer tree shows up as "removed".
        new.remove(dead);
        let d = compare(&old, &new);
        assert_eq!(d.nodes.len(), 3);
        assert_eq!(d.nodes[2].name, "Temp");
        assert_eq!(d.nodes[2].change, Change::Removed);
        let (bigger, _) = build(25);
        let d = compare(&old, &bigger);
        assert_eq!(d.nodes.len(), 3);
        assert_eq!(d.nodes[2].delta(), 5);
    }

    #[test]
    fn a_million_files_are_saved_loaded_and_compared_quickly() {
        use std::time::Instant;
        let dir = TempDir::new("million");
        let path = dir.file("big.sfsnap");
        let tree = crate::analysis::tests::big_tree();

        let start = Instant::now();
        let meta = save(&tree, &path, "big", 1).unwrap();
        let saved = start.elapsed();
        let bytes = std::fs::metadata(&path).unwrap().len();
        println!(
            "snapshot 1M: save {saved:?}, file {bytes} bytes ({:.1} bytes per node)",
            bytes as f64 / tree.len() as f64
        );
        assert_eq!(meta.files, 1_000_000);

        let start = Instant::now();
        let (_, mut loaded) = load(&path).unwrap();
        let loaded_in = start.elapsed();
        println!("snapshot 1M: load {loaded_in:?}");
        assert_eq!(loaded.len(), tree.len());
        assert_eq!(loaded.node(ROOT).size, tree.node(ROOT).size);
        assert_eq!(loaded.node(ROOT).alloc, tree.node(ROOT).alloc);
        assert_eq!(loaded.node(ROOT).dirs, tree.node(ROOT).dirs);
        for id in [1u32, 2, 3, 500_000, 1_002_020] {
            assert_eq!(loaded.path(id), tree.path(id));
            assert_eq!(loaded.node(id).size, tree.node(id).size);
            assert_eq!(loaded.node(id).mtime, tree.node(id).mtime);
            assert_eq!(loaded.node(id).ext, tree.node(id).ext);
        }

        let start = Instant::now();
        let same = compare(&tree, &loaded);
        let compared = start.elapsed();
        println!("snapshot 1M: compare identical {compared:?}");
        assert!(same.is_unchanged());

        // Remove one folder and one file, then compare again.
        let folder = (1..loaded.len() as NodeId)
            .find(|&i| loaded.name(i) == "Folder 0777")
            .unwrap();
        let file = (1..loaded.len() as NodeId)
            .find(|&i| loaded.name(i).starts_with("item_0000042"))
            .unwrap();
        let (folder_size, file_size) = (loaded.node(folder).size, loaded.node(file).size);
        loaded.remove(folder);
        loaded.remove(file);
        let start = Instant::now();
        let d = compare(&tree, &loaded);
        let compared_changed = start.elapsed();
        println!("snapshot 1M: compare changed   {compared_changed:?}");
        assert_eq!(d.nodes[0].delta(), -((folder_size + file_size) as i64));
        let removed: Vec<&DiffNode> = d
            .nodes
            .iter()
            .filter(|n| n.change == Change::Removed)
            .collect();
        assert_eq!(removed.len(), 2);
        assert_eq!(d.top(5, false, true).len(), 4);

        let limit = std::time::Duration::from_secs(20);
        assert!(saved < limit && loaded_in < limit && compared < limit && compared_changed < limit);
    }
}
