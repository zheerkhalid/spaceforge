//! The fast scan: reading the NTFS master file table (MFT) directly.
//!
//! Every file and folder of an NTFS volume is described by a small record in
//! one big table. Reading that table sequentially (a few hundred MB even for
//! millions of files) replaces millions of directory queries.
//!
//! Pipeline: boot sector -> record 0 (the MFT describes itself) -> the run
//! list of the MFT -> all records in big sequential reads -> a compact table
//! (one fixed-size entry per record, one shared name buffer) -> the [`Tree`],
//! built from the root directory downwards.
//!
//! All volume access goes through [`VolumeIo`], so the whole pipeline also
//! runs on an in-memory image; that is how it is tested. Nothing read from
//! the volume is trusted: every offset and length is checked, and a record
//! that does not verify is skipped.

use super::ffi::{self, Handle};
use super::{Progress, CANCELLED};
use crate::tree::{flags, NodeId, Tree};
use crate::util::filetime_to_unix;
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Condvar, Mutex};

/// Random-access reads from a volume.
pub trait VolumeIo {
    /// Fills `buf` from byte `offset` of the volume. Offset and length are
    /// always multiples of the sector size.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<()>;
}

/// A real volume such as `\\.\C:`. Opening it needs administrator rights.
pub struct VolumeHandle {
    handle: Handle,
}

impl VolumeHandle {
    /// `root` is a drive root such as `C:\`.
    pub fn open(root: &str) -> Result<Self, String> {
        let letter = root
            .chars()
            .next()
            .filter(|c| c.is_ascii_alphabetic())
            .ok_or_else(|| format!("\"{root}\" is not a drive"))?;
        let path = crate::sys::wide(&format!("\\\\.\\{letter}:"));
        Handle::open(&path, ffi::GENERIC_READ, ffi::FILE_FLAG_SEQUENTIAL_SCAN)
            .map(|handle| VolumeHandle { handle })
            .map_err(|code| {
                format!(
                    "the volume could not be opened: {}",
                    ffi::error_text(code).trim_end_matches('.')
                )
            })
    }
}

impl VolumeIo for VolumeHandle {
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let ok =
            unsafe { ffi::SetFilePointerEx(self.handle.0, offset as i64, std::ptr::null_mut(), 0) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut done = 0usize;
        while done < buf.len() {
            // Lengths stay sector-aligned: chunks are far below 4 GB.
            let want = (buf.len() - done).min(1 << 30) as u32;
            let mut got = 0u32;
            let ok = unsafe {
                ffi::ReadFile(
                    self.handle.0,
                    buf[done..].as_mut_ptr(),
                    want,
                    &mut got,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                return Err(std::io::Error::last_os_error());
            }
            if got == 0 {
                return Err(std::io::ErrorKind::UnexpectedEof.into());
            }
            done += got as usize;
        }
        Ok(())
    }
}

/// What the MFT scan produces.
pub struct MftOutput {
    /// Virtual root + one scan root, aggregated.
    pub tree: Tree,
    /// Number of records in the MFT.
    pub records: u64,
    /// Files and folders that were left out because their chain of parent
    /// folders does not lead to the root directory.
    pub dropped: u64,
}

/// Scans the NTFS volume behind a drive root such as `C:\`.
pub fn scan_drive(root: &str, threads: usize, progress: &Progress) -> Result<MftOutput, String> {
    let mut volume = VolumeHandle::open(root)?;
    scan_volume(&mut volume, root, threads, progress)
}

/// Runs the whole pipeline on any [`VolumeIo`]. `root_name` becomes the name
/// of the scan root (`C:\`). `threads` = parser threads, 0 = automatic.
pub fn scan_volume(
    io: &mut dyn VolumeIo,
    root_name: &str,
    threads: usize,
    progress: &Progress,
) -> Result<MftOutput, String> {
    let threads = match threads {
        // Parsing is a small part of the work next to reading; a few threads
        // are enough to keep up with a fast SSD.
        0 => std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .clamp(1, 8),
        n => n.min(32),
    };
    scan_with(io, root_name, threads, DEFAULT_CHUNK, progress)
}

/// Bytes per sequential read of the MFT.
const DEFAULT_CHUNK: usize = 4 << 20;

// ------------------------------------------------------------- on-disk format

const SECTOR: usize = 512; // the stride of the update sequence array
const ROOT_RECORD: u32 = 5;
const BADCLUS_RECORD: u64 = 8;

const ATTR_STANDARD_INFORMATION: u32 = 0x10;
const ATTR_ATTRIBUTE_LIST: u32 = 0x20;
const ATTR_FILE_NAME: u32 = 0x30;
const ATTR_DATA: u32 = 0x80;
const ATTR_REPARSE_POINT: u32 = 0xC0;
const ATTR_END: u32 = 0xFFFF_FFFF;

const REPARSE_TAG_WOF: u32 = 0x8000_0017;
const REPARSE_TAG_CLOUD: u32 = 0x9000_001A;
const REPARSE_TAG_CLOUD_MASK: u32 = 0xFFFF_0FFF;

#[inline]
fn rd16(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(off..off + 2)?.try_into().ok()?))
}

#[inline]
fn rd32(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}

#[inline]
fn rd64(b: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(off..off + 8)?.try_into().ok()?))
}

/// The numbers from the boot sector that the reader needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    pub bytes_per_sector: u64,
    pub cluster_size: u64,
    pub total_clusters: u64,
    /// First cluster of the MFT.
    pub mft_lcn: u64,
    /// Bytes per file record (1024 or 4096 in practice).
    pub record_size: usize,
}

impl Geometry {
    fn volume_bytes(&self) -> u64 {
        self.total_clusters.saturating_mul(self.cluster_size)
    }
}

/// Parses and validates an NTFS boot sector.
pub fn parse_boot(b: &[u8]) -> Result<Geometry, String> {
    let bad = |what: &str| format!("not a valid NTFS boot sector ({what})");
    if b.len() < 0x48 || &b[3..11] != b"NTFS    " {
        return Err("the volume is not NTFS".into());
    }
    let bps = rd16(b, 0x0B).unwrap_or(0) as u64;
    if !(256..=4096).contains(&bps) || !bps.is_power_of_two() {
        return Err(bad("sector size"));
    }
    // Sectors per cluster: a plain count up to 0x80; larger values are the
    // negative exponent of a power of two (0xF4 = -12 = 4096 sectors).
    let spc = match b[0x0D] {
        0 => return Err(bad("cluster size")),
        v @ 1..=0x80 => v as u64,
        v => {
            let shift = 256 - v as u32;
            if shift > 20 {
                return Err(bad("cluster size"));
            }
            1u64 << shift
        }
    };
    let cluster_size = bps * spc;
    if !spc.is_power_of_two() || cluster_size > 64 << 20 {
        return Err(bad("cluster size"));
    }
    let total_sectors = rd64(b, 0x28).unwrap_or(0);
    let total_clusters = total_sectors / spc;
    let volume_ok = total_clusters
        .checked_mul(cluster_size)
        .is_some_and(|bytes| bytes < 1 << 60);
    if total_clusters == 0 || !volume_ok {
        return Err(bad("volume size"));
    }
    let mft_lcn = rd64(b, 0x30).unwrap_or(0);
    if mft_lcn == 0 || mft_lcn >= total_clusters {
        return Err(bad("MFT position"));
    }
    // Clusters per file record: positive = clusters, negative = 2^(-v) bytes.
    let record_size = match b[0x40] as i8 {
        v if v > 0 => (v as u64).saturating_mul(cluster_size),
        v if (-16..=-9).contains(&v) => 1u64 << (-v) as u32,
        _ => return Err(bad("record size")),
    };
    if !record_size.is_power_of_two()
        || !(512..=65536).contains(&record_size)
        || !record_size.is_multiple_of(bps)
    {
        return Err(bad("record size"));
    }
    Ok(Geometry {
        bytes_per_sector: bps,
        cluster_size,
        total_clusters,
        mft_lcn,
        record_size: record_size as usize,
    })
}

/// Verifies the magic and the update sequence array of a record and puts the
/// original bytes back at the end of each 512-byte sector. Returns false for
/// anything that is not a complete, consistent FILE record.
fn apply_fixup(rec: &mut [u8]) -> bool {
    let size = rec.len();
    if size < SECTOR || !size.is_multiple_of(SECTOR) || &rec[0..4] != b"FILE" {
        return false;
    }
    let (Some(usa_off), Some(usa_count)) = (rd16(rec, 4), rd16(rec, 6)) else {
        return false;
    };
    let (usa_off, usa_count) = (usa_off as usize, usa_count as usize);
    // One entry per sector plus the check value; the array lies in the
    // header, before the first position it protects.
    if usa_count != size / SECTOR + 1 || usa_off < 0x28 || usa_off + usa_count * 2 > SECTOR - 2 {
        return false;
    }
    let check = [rec[usa_off], rec[usa_off + 1]];
    for i in 1..usa_count {
        let p = i * SECTOR - 2;
        if rec[p] != check[0] || rec[p + 1] != check[1] {
            return false; // a torn write: the sector is from another generation
        }
    }
    for i in 1..usa_count {
        let p = i * SECTOR - 2;
        rec[p] = rec[usa_off + i * 2];
        rec[p + 1] = rec[usa_off + i * 2 + 1];
    }
    true
}

struct Header {
    seq: u16,
    in_use: bool,
    dir: bool,
    first_attr: usize,
    used: usize,
    /// 0 for a base record; otherwise the reference to the base record.
    base: u64,
}

/// The fixed part of a FILE record (after [`apply_fixup`]).
fn parse_header(rec: &[u8]) -> Option<Header> {
    let seq = rd16(rec, 0x10)?;
    let first_attr = rd16(rec, 0x14)? as usize;
    let fl = rd16(rec, 0x16)?;
    let used = rd32(rec, 0x18)? as usize;
    let base = rd64(rec, 0x20)?;
    if first_attr < 0x2A || used > rec.len() || first_attr + 8 > used {
        return None;
    }
    Some(Header {
        seq,
        in_use: fl & 0x01 != 0,
        dir: fl & 0x02 != 0,
        first_attr,
        used,
        base,
    })
}

/// One attribute of a record; `raw` is exactly the attribute.
struct Attr<'a> {
    ty: u32,
    raw: &'a [u8],
    non_resident: bool,
    named: bool,
    flags: u16,
}

impl<'a> Attr<'a> {
    /// The value of a resident attribute.
    fn value(&self) -> Option<&'a [u8]> {
        if self.non_resident {
            return None;
        }
        let len = rd32(self.raw, 0x10)? as usize;
        let off = rd16(self.raw, 0x14)? as usize;
        self.raw.get(off..off.checked_add(len)?)
    }

    fn start_vcn(&self) -> Option<u64> {
        if self.non_resident {
            rd64(self.raw, 0x10)
        } else {
            None
        }
    }

    /// The bytes of the run list of a non-resident attribute.
    fn run_list(&self) -> Option<&'a [u8]> {
        if !self.non_resident {
            return None;
        }
        let off = rd16(self.raw, 0x20)? as usize;
        self.raw.get(off..)
    }
}

enum Step<'a> {
    Attr(Attr<'a>, usize),
    End,
    Corrupt,
}

/// Reads the attribute at `off`, checking every length against the record.
fn read_attr(rec: &[u8], off: usize, used: usize) -> Step<'_> {
    let Some(ty) = rd32(rec, off) else {
        return Step::Corrupt;
    };
    if off + 4 > used {
        return Step::Corrupt;
    }
    if ty == ATTR_END {
        return Step::End;
    }
    let Some(len) = rd32(rec, off + 4) else {
        return Step::Corrupt;
    };
    let len = len as usize;
    // Lengths are multiples of 8 and at least a resident header.
    if len < 0x18 || !len.is_multiple_of(8) || len > used || off > used - len {
        return Step::Corrupt;
    }
    let raw = &rec[off..off + len];
    let non_resident = match raw[8] {
        0 => false,
        1 => true,
        _ => return Step::Corrupt,
    };
    let name_len = raw[9] as usize;
    let name_off = rd16(raw, 0x0A).unwrap_or(0) as usize;
    if name_len > 0 && name_off + name_len * 2 > len {
        return Step::Corrupt;
    }
    let flags = rd16(raw, 0x0C).unwrap_or(0);
    if non_resident {
        let run_off = rd16(raw, 0x20).unwrap_or(0) as usize;
        if len < 0x40 || run_off < 0x40 || run_off > len {
            return Step::Corrupt;
        }
    } else {
        let value_len = rd32(raw, 0x10).unwrap_or(u32::MAX) as usize;
        let value_off = rd16(raw, 0x14).unwrap_or(0) as usize;
        if value_off < 0x18 || value_off > len || value_len > len - value_off {
            return Step::Corrupt;
        }
    }
    Step::Attr(
        Attr {
            ty,
            raw,
            non_resident,
            named: name_len > 0,
            flags,
        },
        off + len,
    )
}

/// A piece of a non-resident attribute: `len` clusters starting at virtual
/// cluster `vcn`, stored at logical cluster `lcn`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Run {
    vcn: u64,
    lcn: u64,
    len: u64,
}

/// Decodes a run list and appends it to `out`. Sparse runs (holes) and runs
/// outside the volume are errors: the MFT and attribute lists have neither.
fn decode_runs(
    data: &[u8],
    start_vcn: u64,
    total_clusters: u64,
    out: &mut Vec<Run>,
) -> Result<(), &'static str> {
    let mut pos = 0usize;
    let mut vcn = start_vcn;
    let mut lcn: i64 = 0;
    loop {
        let Some(&head) = data.get(pos) else {
            return Err("run list is not terminated");
        };
        if head == 0 {
            return Ok(());
        }
        let len_bytes = (head & 0x0F) as usize;
        let off_bytes = (head >> 4) as usize;
        if len_bytes == 0 || len_bytes > 8 || off_bytes > 8 {
            return Err("run list is malformed");
        }
        let Some(field) = data.get(pos + 1..pos + 1 + len_bytes + off_bytes) else {
            return Err("run list is cut off");
        };
        let mut len = 0u64;
        for (i, &b) in field[..len_bytes].iter().enumerate() {
            len |= (b as u64) << (8 * i);
        }
        if off_bytes == 0 {
            return Err("run list has a hole");
        }
        let mut delta = 0i64;
        for (i, &b) in field[len_bytes..].iter().enumerate() {
            delta |= (b as i64) << (8 * i);
        }
        // Sign-extend.
        let shift = 64 - 8 * off_bytes as u32;
        delta = (delta << shift) >> shift;
        lcn = lcn.checked_add(delta).ok_or("run list is malformed")?;
        if len == 0 || lcn < 0 {
            return Err("run list is malformed");
        }
        let end = (lcn as u64)
            .checked_add(len)
            .ok_or("run list is malformed")?;
        if end > total_clusters {
            return Err("run list points outside the volume");
        }
        out.push(Run {
            vcn,
            lcn: lcn as u64,
            len,
        });
        vcn = vcn.checked_add(len).ok_or("run list is malformed")?;
        pos += 1 + len_bytes + off_bytes;
    }
}

/// Reads `buf.len()` bytes at byte `voff` of the stream described by `runs`
/// (sorted, without gaps, starting at VCN 0). Offset and length must be
/// sector-aligned; pieces end on cluster boundaries, so every read is too.
fn read_virtual(
    io: &mut dyn VolumeIo,
    runs: &[Run],
    cluster: u64,
    voff: u64,
    buf: &mut [u8],
) -> Result<(), String> {
    let mut done = 0usize;
    while done < buf.len() {
        let pos = voff + done as u64;
        let vcn = pos / cluster;
        let idx = runs.partition_point(|r| r.vcn + r.len <= vcn);
        let run = runs
            .get(idx)
            .filter(|r| r.vcn <= vcn)
            .ok_or("the MFT is shorter than announced")?;
        let in_run = pos - run.vcn * cluster;
        let left = run.len * cluster - in_run;
        let n = left.min((buf.len() - done) as u64) as usize;
        io.read_at(run.lcn * cluster + in_run, &mut buf[done..done + n])
            .map_err(|e| format!("reading the volume failed: {e}"))?;
        done += n;
    }
    Ok(())
}

// ------------------------------------------------------- locating the MFT

/// Where the MFT lies and how long it is.
struct MftMap {
    runs: Vec<Run>,
    records: u64,
}

fn read_record(
    io: &mut dyn VolumeIo,
    geom: &Geometry,
    runs: Option<&[Run]>,
    number: u64,
) -> Result<Vec<u8>, String> {
    let mut rec = vec![0u8; geom.record_size];
    match runs {
        None => io
            .read_at(geom.mft_lcn * geom.cluster_size, &mut rec)
            .map_err(|e| format!("reading the volume failed: {e}"))?,
        Some(runs) => {
            let voff = number
                .checked_mul(geom.record_size as u64)
                .ok_or("the MFT is damaged")?;
            read_virtual(io, runs, geom.cluster_size, voff, &mut rec)?;
        }
    }
    if !apply_fixup(&mut rec) {
        return Err(format!("MFT record {number} is damaged"));
    }
    Ok(rec)
}

/// The unnamed, non-resident `$DATA` attributes of a record of the MFT file.
fn mft_data_attrs<'a>(rec: &'a [u8], hdr: &Header) -> Result<Vec<Attr<'a>>, String> {
    let mut out = Vec::new();
    let mut off = hdr.first_attr;
    loop {
        match read_attr(rec, off, hdr.used) {
            Step::End => return Ok(out),
            Step::Corrupt => return Err("the MFT's own record is damaged".into()),
            Step::Attr(a, next) => {
                if (a.ty == ATTR_DATA && a.non_resident && !a.named) || a.ty == ATTR_ATTRIBUTE_LIST
                {
                    out.push(a);
                }
                off = next;
            }
        }
    }
}

/// Works out the complete run list of the MFT, starting from record 0.
///
/// On a fragmented volume the run list does not fit into record 0: the rest
/// is in extension records named by record 0's `$ATTRIBUTE_LIST`. Those
/// records are part of the MFT, at positions covered by the runs known so
/// far, so the map is extended piece by piece in VCN order.
fn locate_mft(io: &mut dyn VolumeIo, geom: &Geometry) -> Result<MftMap, String> {
    let rec0 = read_record(io, geom, None, 0)?;
    let hdr = parse_header(&rec0).ok_or("MFT record 0 is damaged")?;
    if !hdr.in_use || hdr.base != 0 {
        return Err("MFT record 0 is damaged".into());
    }
    let mut runs = Vec::new();
    let mut real_size = None;
    let mut list: Option<Vec<u8>> = None;
    for a in mft_data_attrs(&rec0, &hdr)? {
        if a.ty == ATTR_DATA {
            if a.start_vcn() != Some(0) || real_size.is_some() {
                continue;
            }
            real_size = rd64(a.raw, 0x30);
            let rl = a.run_list().ok_or("MFT record 0 is damaged")?;
            decode_runs(rl, 0, geom.total_clusters, &mut runs)?;
        } else if list.is_none() {
            list = Some(read_attribute_list(io, geom, &a)?);
        }
    }
    let real_size = real_size.ok_or("MFT record 0 has no data runs")?;
    if runs.is_empty() || runs[0].lcn != geom.mft_lcn {
        return Err("MFT record 0 does not match the boot sector".into());
    }

    if let Some(list) = list {
        // (start VCN, record number) of the further pieces of the run list.
        let mut pieces: Vec<(u64, u64)> = Vec::new();
        let mut off = 0usize;
        while let (Some(ty), Some(len)) = (rd32(&list, off), rd16(&list, off + 4)) {
            let len = len as usize;
            if len < 0x1A || off + len > list.len() {
                return Err("the MFT's attribute list is damaged".into());
            }
            let name_len = list[off + 6];
            let vcn = rd64(&list, off + 8).unwrap_or(0);
            let reference = rd64(&list, off + 0x10).unwrap_or(0) & 0xFFFF_FFFF_FFFF;
            if ty == ATTR_DATA && name_len == 0 && vcn > 0 && reference != 0 {
                pieces.push((vcn, reference));
            }
            off += len;
        }
        pieces.sort_unstable();
        pieces.dedup();
        for (vcn, number) in pieces {
            let known = runs.last().map(|r| r.vcn + r.len).unwrap_or(0);
            if vcn < known {
                continue;
            }
            if vcn > known {
                return Err("the MFT's run list has a gap".into());
            }
            let rec = read_record(io, geom, Some(&runs), number)?;
            let h = parse_header(&rec).ok_or("an MFT extension record is damaged")?;
            if !h.in_use || h.base & 0xFFFF_FFFF_FFFF != 0 || h.base == 0 {
                return Err("an MFT extension record is damaged".into());
            }
            let before = runs.len();
            for a in mft_data_attrs(&rec, &h)? {
                if a.ty == ATTR_DATA && a.start_vcn() == Some(vcn) {
                    let rl = a.run_list().ok_or("an MFT extension record is damaged")?;
                    decode_runs(rl, vcn, geom.total_clusters, &mut runs)?;
                    break;
                }
            }
            if runs.len() == before {
                return Err("an MFT extension record is damaged".into());
            }
        }
    }

    let mapped_clusters = runs.last().map(|r| r.vcn + r.len).unwrap_or(0);
    if mapped_clusters > geom.total_clusters {
        return Err("the MFT's run list is larger than the volume".into());
    }
    let mapped = mapped_clusters * geom.cluster_size;
    // Never continue with a part of the table: the result would look like a
    // drive with files missing.
    if mapped < real_size {
        return Err("the MFT's run list is incomplete".into());
    }
    let records = real_size.min(mapped) / geom.record_size as u64;
    if records <= ROOT_RECORD as u64 {
        return Err("the MFT is empty".into());
    }
    if records >= (u32::MAX - 16) as u64 {
        return Err("the MFT is too large".into());
    }
    Ok(MftMap { runs, records })
}

/// The contents of an `$ATTRIBUTE_LIST`, resident or not.
fn read_attribute_list(
    io: &mut dyn VolumeIo,
    geom: &Geometry,
    a: &Attr<'_>,
) -> Result<Vec<u8>, String> {
    const DAMAGED: &str = "the MFT's attribute list is damaged";
    if !a.non_resident {
        return Ok(a.value().ok_or(DAMAGED)?.to_vec());
    }
    if a.start_vcn() != Some(0) {
        return Err(DAMAGED.into());
    }
    let size = rd64(a.raw, 0x30).ok_or(DAMAGED)?;
    // The format limits attribute lists to 256 KB.
    if size > 1 << 20 {
        return Err(DAMAGED.into());
    }
    let mut runs = Vec::new();
    decode_runs(
        a.run_list().ok_or(DAMAGED)?,
        0,
        geom.total_clusters,
        &mut runs,
    )?;
    let padded = size.div_ceil(geom.cluster_size) * geom.cluster_size;
    let mut buf = vec![0u8; padded as usize];
    read_virtual(io, &runs, geom.cluster_size, 0, &mut buf).map_err(|_| DAMAGED.to_string())?;
    buf.truncate(size as usize);
    Ok(buf)
}

// --------------------------------------------------------- parsing records

// Bits of `FileRec::fl`.
const F_USED: u16 = 1 << 0;
const F_DIR: u16 = 1 << 1;
const F_COMPRESSED: u16 = 1 << 2;
const F_SPARSE: u16 = 1 << 3;
const F_HIDDEN: u16 = 1 << 4;
const F_SYSTEM: u16 = 1 << 5;
const F_OFFLINE: u16 = 1 << 6;
/// Junction, symbolic link or another name-surrogate reparse point.
const F_SURROGATE: u16 = 1 << 7;
/// A cloud files placeholder.
const F_CLOUD: u16 = 1 << 8;
const F_HAS_NAME: u16 = 1 << 9;
/// Already placed in the tree.
const F_VISITED: u16 = 1 << 10;
/// The unnamed data stream was seen (so `size` is known).
const F_HAS_SIZE: u16 = 1 << 11;
/// The file is compressed by the Windows overlay filter (CompactOS).
const F_WOF: u16 = 1 << 12;
/// The file's first name is in the tree and carries its sizes.
const F_PRIMARY_DONE: u16 = 1 << 13;
/// Flags an extension record may add to its base record.
const F_MERGE: u16 = F_COMPRESSED | F_SPARSE | F_SURROGATE | F_CLOUD | F_HAS_SIZE | F_WOF;

/// One MFT record in the intermediate table: 32 bytes, index = record number.
#[derive(Clone, Copy, Default)]
struct FileRec {
    size: u64,
    alloc: u64,
    mtime: i64,
    fl: u16,
    seq: u16,
}

/// One name of a file: 20 bytes plus the text in the shared buffer.
#[derive(Clone, Copy)]
struct NameEnt {
    /// The (base) record the name belongs to.
    rec: u32,
    /// The directory the name is in; `u32::MAX` = entry discarded.
    parent: u32,
    /// Offset of the UTF-8 text in the name buffer.
    off: u32,
    len: u16,
    parent_seq: u16,
    /// For a name found in an extension record: the sequence number its
    /// base reference expects (0 = not checked).
    base_seq: u16,
    /// 1 = the first name stored in the file's base record.
    primary: u16,
}

/// What an extension record contributes to its base record.
struct ExtRec {
    base: u32,
    base_seq: u16,
    fl: u16,
    size: u64,
    alloc: u64,
}

/// The parsed form of one chunk of the MFT.
#[derive(Default)]
struct ChunkOut {
    index: usize,
    recs: Vec<FileRec>,
    names: Vec<NameEnt>,
    text: Vec<u8>,
    exts: Vec<ExtRec>,
}

/// What the attributes of one record add up to.
#[derive(Default)]
struct Acc {
    size: u64,
    alloc: u64,
    mtime: i64,
    fl: u16,
}

/// Scratch space reused from record to record.
#[derive(Default)]
struct Scratch {
    /// (parent reference, offset of the name in the record, length in characters)
    names: Vec<(u64, usize, usize)>,
}

/// Walks the attributes of a record. Returns false if anything in it points
/// outside the record; the record is then ignored as a whole.
fn parse_attrs(
    rec: &[u8],
    hdr: &Header,
    owner: u64,
    volume_bytes: u64,
    acc: &mut Acc,
    scratch: &mut Scratch,
) -> bool {
    scratch.names.clear();
    let mut off = hdr.first_attr;
    loop {
        let (a, next) = match read_attr(rec, off, hdr.used) {
            Step::End => return true,
            Step::Corrupt => return false,
            Step::Attr(a, next) => (a, next),
        };
        match a.ty {
            ATTR_STANDARD_INFORMATION => {
                if let Some(v) = a.value() {
                    if let Some(t) = rd64(v, 0x08) {
                        acc.mtime = if t == 0 || t > i64::MAX as u64 {
                            0
                        } else {
                            filetime_to_unix(t)
                        };
                    }
                    if let Some(attrs) = rd32(v, 0x20) {
                        if attrs & ffi::FILE_ATTRIBUTE_HIDDEN != 0 {
                            acc.fl |= F_HIDDEN;
                        }
                        if attrs & ffi::FILE_ATTRIBUTE_SYSTEM != 0 {
                            acc.fl |= F_SYSTEM;
                        }
                        if attrs & ffi::FILE_ATTRIBUTE_COMPRESSED != 0 {
                            acc.fl |= F_COMPRESSED;
                        }
                        if attrs & ffi::FILE_ATTRIBUTE_SPARSE_FILE != 0 {
                            acc.fl |= F_SPARSE;
                        }
                        if attrs & ffi::OFFLINE_MASK != 0 {
                            acc.fl |= F_OFFLINE;
                        }
                    }
                }
            }
            ATTR_FILE_NAME => {
                let Some(v) = a.value() else { return false };
                let (Some(parent), Some(&chars), Some(&namespace)) =
                    (rd64(v, 0), v.get(0x40), v.get(0x41))
                else {
                    return false;
                };
                let chars = chars as usize;
                if 0x42 + chars * 2 > v.len() {
                    return false;
                }
                // Namespace 2 is the DOS (8.3) alias of a name that is also
                // present in its long form.
                if namespace != 2 && chars > 0 {
                    let value_off = rd16(a.raw, 0x14).unwrap_or(0) as usize;
                    scratch.names.push((parent, off + value_off + 0x42, chars));
                }
            }
            ATTR_DATA => {
                if !a.non_resident {
                    // Resident data lives inside the record: no clusters.
                    if !a.named {
                        acc.size = rd32(a.raw, 0x10).unwrap_or(0) as u64;
                        acc.fl |= F_HAS_SIZE;
                    }
                } else if a.start_vcn() == Some(0) {
                    // Only the first piece of a stream carries its sizes.
                    let allocated = rd64(a.raw, 0x28).unwrap_or(0);
                    let real = rd64(a.raw, 0x30).unwrap_or(0);
                    let unit = rd16(a.raw, 0x22).unwrap_or(0);
                    let run_off = rd16(a.raw, 0x20).unwrap_or(0);
                    // Compressed and sparse streams have one more field: the
                    // clusters really in use.
                    let has_total = (unit != 0 || a.flags & 0x80FF != 0) && run_off >= 0x48;
                    let mut on_disk = allocated;
                    if has_total {
                        on_disk = rd64(a.raw, 0x40).unwrap_or(allocated).min(allocated);
                    }
                    if on_disk > volume_bytes {
                        on_disk = 0; // nonsense; do not let it poison the totals
                    }
                    // $BadClus:$Bad spans the whole volume without using it.
                    if owner == BADCLUS_RECORD && a.named {
                        on_disk = 0;
                    }
                    acc.alloc = acc.alloc.saturating_add(on_disk);
                    if !a.named {
                        acc.size = if real > i64::MAX as u64 { 0 } else { real };
                        acc.fl |= F_HAS_SIZE;
                    }
                }
                if !a.named {
                    if a.flags & 0x00FF != 0 {
                        acc.fl |= F_COMPRESSED;
                    }
                    if a.flags & 0x8000 != 0 {
                        acc.fl |= F_SPARSE;
                    }
                }
            }
            ATTR_REPARSE_POINT => {
                if let Some(tag) = a.value().and_then(|v| rd32(v, 0)) {
                    if tag & ffi::REPARSE_NAME_SURROGATE != 0 {
                        acc.fl |= F_SURROGATE;
                    } else if tag == REPARSE_TAG_WOF {
                        acc.fl |= F_WOF;
                    } else if tag & REPARSE_TAG_CLOUD_MASK == REPARSE_TAG_CLOUD {
                        acc.fl |= F_CLOUD;
                    }
                }
            }
            _ => {}
        }
        off = next;
    }
}

/// Parses `count` records from `buf` (fixups are applied in place) into `out`.
fn parse_chunk(
    buf: &mut [u8],
    first: u64,
    count: usize,
    geom: &Geometry,
    out: &mut ChunkOut,
    progress: &Progress,
) {
    let rs = geom.record_size;
    let volume_bytes = geom.volume_bytes();
    let mut scratch = Scratch::default();
    let (mut files, mut dirs, mut bytes) = (0u64, 0u64, 0u64);
    out.recs.clear();
    out.recs.resize(count, FileRec::default());
    for i in 0..count {
        let Some(rec) = buf.get_mut(i * rs..(i + 1) * rs) else {
            break;
        };
        if !apply_fixup(rec) {
            continue;
        }
        let rec = &*rec;
        let Some(hdr) = parse_header(rec) else {
            continue;
        };
        if !hdr.in_use {
            continue;
        }
        let number = first + i as u64;
        let base_no = hdr.base & 0xFFFF_FFFF_FFFF;
        let is_ext = hdr.base != 0;
        if is_ext && (base_no == number || base_no >= u32::MAX as u64) {
            continue;
        }
        let owner = if is_ext { base_no } else { number };
        let mut acc = Acc::default();
        if !parse_attrs(rec, &hdr, owner, volume_bytes, &mut acc, &mut scratch) {
            continue;
        }
        let base_seq = if is_ext { (hdr.base >> 48) as u16 } else { 0 };
        let mut primary = !is_ext as u16;
        for &(parent, name_off, chars) in &scratch.names {
            let parent_no = parent & 0xFFFF_FFFF_FFFF;
            let Some(raw) = rec.get(name_off..name_off + chars * 2) else {
                continue;
            };
            if parent_no >= u32::MAX as u64 || out.text.len() > (u32::MAX - 4096) as usize {
                continue;
            }
            let text_off = out.text.len();
            let units = raw
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c));
            let mut utf8 = [0u8; 4];
            for c in char::decode_utf16(units) {
                let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
                out.text
                    .extend_from_slice(c.encode_utf8(&mut utf8).as_bytes());
            }
            out.names.push(NameEnt {
                rec: owner as u32,
                parent: parent_no as u32,
                off: text_off as u32,
                len: (out.text.len() - text_off) as u16,
                parent_seq: (parent >> 48) as u16,
                base_seq,
                primary,
            });
            primary = 0;
        }
        if is_ext {
            let fl = acc.fl & F_MERGE;
            if fl != 0 || acc.alloc != 0 {
                out.exts.push(ExtRec {
                    base: base_no as u32,
                    base_seq,
                    fl,
                    size: acc.size,
                    alloc: acc.alloc,
                });
            }
        } else {
            let mut fl = acc.fl | F_USED;
            if hdr.dir {
                fl |= F_DIR;
                dirs += 1;
            } else {
                files += 1;
                bytes += acc.size;
            }
            out.recs[i] = FileRec {
                size: acc.size,
                alloc: acc.alloc,
                mtime: acc.mtime,
                fl,
                seq: hdr.seq,
            };
        }
    }
    progress.files.fetch_add(files, Ordering::Relaxed);
    progress.dirs.fetch_add(dirs, Ordering::Relaxed);
    progress.bytes.fetch_add(bytes, Ordering::Relaxed);
}

// ------------------------------------------------------------ the pipeline

struct Job {
    index: usize,
    first: u64,
    count: usize,
    buf: Vec<u8>,
}

struct JobQueue {
    jobs: VecDeque<Job>,
    /// No more jobs will come (or a worker died): finish up.
    closed: bool,
    spare: Vec<Vec<u8>>,
}

struct Pipe {
    queue: Mutex<JobQueue>,
    job_ready: Condvar,
    space_ready: Condvar,
    done: Mutex<Vec<ChunkOut>>,
}

/// Closes the queue when a parser thread ends, so that nobody waits for it.
struct CloseOnPanic<'a>(&'a Pipe);

impl Drop for CloseOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            if let Ok(mut q) = self.0.queue.lock() {
                q.closed = true;
            }
            self.0.job_ready.notify_all();
            self.0.space_ready.notify_all();
        }
    }
}

fn scan_with(
    io: &mut dyn VolumeIo,
    root_name: &str,
    threads: usize,
    chunk_bytes: usize,
    progress: &Progress,
) -> Result<MftOutput, String> {
    let cancelled = || progress.cancel.load(Ordering::Relaxed);
    if let Ok(mut cur) = progress.current.lock() {
        *cur = format!("{root_name} (master file table)");
    }

    // 1. Boot sector. Read a whole 4 KB so that the request is aligned for
    //    every sector size; tiny test images get a second chance with 512.
    let mut boot = vec![0u8; 4096];
    if io.read_at(0, &mut boot).is_err() {
        boot.truncate(SECTOR);
        io.read_at(0, &mut boot)
            .map_err(|e| format!("reading the volume failed: {e}"))?;
    }
    let geom = parse_boot(&boot)?;

    // 2. The MFT's own record and run list.
    let map = locate_mft(io, &geom)?;
    progress.total_hint.store(map.records, Ordering::Relaxed);

    // 3. All records, in big sequential reads; parsing runs on other threads.
    let rs = geom.record_size as u64;
    let unit = rs.max(geom.cluster_size);
    let chunk = ((chunk_bytes as u64).max(unit) / unit * unit) as usize;
    let per_chunk = chunk as u64 / rs;
    let mapped_bytes = map.runs.last().map(|r| r.vcn + r.len).unwrap_or(0) * geom.cluster_size;
    let total_bytes = map.records * rs;
    let chunk_count = map.records.div_ceil(per_chunk) as usize;

    // Reads chunk `index` into `buf`; returns (first record, record count).
    let mut read_chunk = |index: usize, buf: &mut Vec<u8>| -> Result<(u64, usize), String> {
        let first = index as u64 * per_chunk;
        let voff = first * rs;
        let want = (total_bytes - voff).min(chunk as u64);
        // Whole clusters, but never beyond the end of the last run.
        let len = (want.div_ceil(geom.cluster_size) * geom.cluster_size).min(mapped_bytes - voff);
        buf.resize(len as usize, 0);
        read_virtual(io, &map.runs, geom.cluster_size, voff, buf)?;
        Ok((first, (want.min(len) / rs) as usize))
    };

    let mut chunks: Vec<ChunkOut> = Vec::new();
    if threads <= 1 || chunk_count <= 1 {
        let mut buf = Vec::new();
        for index in 0..chunk_count {
            if cancelled() {
                return Err(CANCELLED.into());
            }
            let (first, count) = read_chunk(index, &mut buf)?;
            let mut out = ChunkOut {
                index,
                ..Default::default()
            };
            parse_chunk(&mut buf, first, count, &geom, &mut out, progress);
            chunks.push(out);
        }
    } else {
        let pipe = Pipe {
            queue: Mutex::new(JobQueue {
                jobs: VecDeque::new(),
                closed: false,
                spare: Vec::new(),
            }),
            job_ready: Condvar::new(),
            space_ready: Condvar::new(),
            done: Mutex::new(Vec::new()),
        };
        // At most this many chunks wait for a parser: bounded memory.
        let limit = threads * 2;
        let result = std::thread::scope(|s| -> Result<(), String> {
            for _ in 0..threads {
                s.spawn(|| {
                    let _guard = CloseOnPanic(&pipe);
                    loop {
                        let mut job = {
                            let mut q = pipe.queue.lock().unwrap();
                            loop {
                                if let Some(job) = q.jobs.pop_front() {
                                    break job;
                                }
                                if q.closed {
                                    return;
                                }
                                q = pipe.job_ready.wait(q).unwrap();
                            }
                        };
                        pipe.space_ready.notify_one();
                        let mut out = ChunkOut {
                            index: job.index,
                            ..Default::default()
                        };
                        parse_chunk(
                            &mut job.buf,
                            job.first,
                            job.count,
                            &geom,
                            &mut out,
                            progress,
                        );
                        pipe.done.lock().unwrap().push(out);
                        pipe.queue.lock().unwrap().spare.push(job.buf);
                    }
                });
            }
            let mut feed = || -> Result<(), String> {
                for index in 0..chunk_count {
                    let mut buf = {
                        let mut q = pipe.queue.lock().unwrap();
                        loop {
                            if q.closed {
                                return Err("a parser thread stopped".into());
                            }
                            if cancelled() {
                                return Err(CANCELLED.into());
                            }
                            if q.jobs.len() < limit {
                                break q.spare.pop().unwrap_or_default();
                            }
                            q = pipe.space_ready.wait(q).unwrap();
                        }
                    };
                    let (first, count) = read_chunk(index, &mut buf)?;
                    pipe.queue.lock().unwrap().jobs.push_back(Job {
                        index,
                        first,
                        count,
                        buf,
                    });
                    pipe.job_ready.notify_one();
                }
                Ok(())
            };
            let fed = feed();
            {
                let mut q = pipe.queue.lock().unwrap();
                if fed.is_err() {
                    q.jobs.clear();
                }
                q.closed = true;
            }
            pipe.job_ready.notify_all();
            fed
        });
        result?;
        chunks = pipe.done.into_inner().unwrap();
        if chunks.len() != chunk_count {
            return Err("a parser thread stopped".into());
        }
        chunks.sort_unstable_by_key(|c| c.index);
    }
    if cancelled() {
        return Err(CANCELLED.into());
    }

    // 4. One table for the whole volume.
    let table = Table::merge(chunks, map.records as usize);
    // 5. The tree.
    table.into_tree(root_name, progress)
}

/// The whole MFT in compact form.
struct Table {
    recs: Vec<FileRec>,
    names: Vec<NameEnt>,
    text: Vec<u8>,
}

impl Table {
    /// Joins the chunks (in record order) and folds the extension records
    /// into their base records.
    fn merge(chunks: Vec<ChunkOut>, records: usize) -> Table {
        let name_count: usize = chunks.iter().map(|c| c.names.len()).sum();
        let text_len: usize = chunks.iter().map(|c| c.text.len()).sum();
        let mut recs: Vec<FileRec> = Vec::with_capacity(records);
        let mut names: Vec<NameEnt> = Vec::with_capacity(name_count);
        let mut text: Vec<u8> = Vec::with_capacity(text_len);
        let mut exts: Vec<ExtRec> = Vec::new();
        // Consuming the chunks one by one frees each as soon as it is copied.
        for mut c in chunks {
            recs.append(&mut c.recs);
            let shift = text.len();
            if shift + c.text.len() >= u32::MAX as usize {
                continue; // more than 4 GB of names: cannot be addressed
            }
            text.append(&mut c.text);
            names.extend(c.names.iter().map(|n| NameEnt {
                off: n.off + shift as u32,
                ..*n
            }));
            exts.append(&mut c.exts);
        }
        recs.resize(records, FileRec::default());

        let matches = |rec: &FileRec, seq: u16| seq == 0 || rec.seq == 0 || rec.seq == seq;
        for e in &exts {
            let Some(base) = recs.get_mut(e.base as usize) else {
                continue;
            };
            if base.fl & F_USED == 0 || !matches(base, e.base_seq) {
                continue; // a leftover that belongs to no living file
            }
            base.alloc = base.alloc.saturating_add(e.alloc);
            if e.fl & F_HAS_SIZE != 0 {
                base.size = e.size;
            }
            base.fl |= e.fl & F_MERGE;
        }
        for n in names.iter_mut() {
            let ok = match recs.get(n.rec as usize) {
                Some(r) => r.fl & F_USED != 0 && matches(r, n.base_seq),
                None => false,
            };
            if !ok || n.parent as usize >= recs.len() {
                n.parent = u32::MAX;
            } else {
                recs[n.rec as usize].fl |= F_HAS_NAME;
            }
        }
        for r in recs.iter_mut() {
            // Files compressed by the overlay filter keep their data in a
            // named stream; the hole in the main stream is an implementation
            // detail, not a sparse file in the user's sense.
            if r.fl & F_WOF != 0 {
                r.fl &= !F_SPARSE;
            }
            // A cloud placeholder whose data was never downloaded.
            if r.fl & F_CLOUD != 0 && r.fl & F_SPARSE != 0 && r.alloc == 0 && r.size > 0 {
                r.fl |= F_OFFLINE;
            }
        }
        Table { recs, names, text }
    }

    /// Builds the tree from the root directory downwards, so that every
    /// folder is added before its contents no matter in which order the
    /// records were stored.
    fn into_tree(mut self, root_name: &str, progress: &Progress) -> Result<MftOutput, String> {
        let n = self.recs.len();
        let root = ROOT_RECORD as usize;
        match self.recs.get(root) {
            Some(r) if r.fl & F_USED != 0 && r.fl & F_DIR != 0 => {}
            _ => return Err("the root directory record is damaged".into()),
        }

        // Children of every directory: name indices grouped by parent record
        // (counting sort; keeps the names of one directory in MFT order).
        let mut start = vec![0u32; n + 2];
        for name in &self.names {
            if name.parent != u32::MAX {
                start[name.parent as usize + 2] += 1;
            }
        }
        for i in 2..start.len() {
            start[i] += start[i - 1];
        }
        let mut order = vec![0u32; *start.last().unwrap_or(&0) as usize];
        for (i, name) in self.names.iter().enumerate() {
            if name.parent != u32::MAX {
                let slot = &mut start[name.parent as usize + 1];
                order[*slot as usize] = i as u32;
                *slot += 1;
            }
        }
        // Now the children of directory d are order[start[d]..start[d + 1]].

        let mut tree = Tree::with_capacity(order.len());
        let root_node = tree.add_root(root_name, 0);
        tree.set_mtime(root_node, self.recs[root].mtime);
        self.recs[root].fl |= F_VISITED;
        let mut stack: Vec<(u32, NodeId)> = vec![(ROOT_RECORD, root_node)];
        let mut stand_ins: Vec<(u32, NodeId)> = Vec::new();
        let mut added = 0u64;
        while let Some((dir, dir_node)) = stack.pop() {
            let dir_seq = self.recs[dir as usize].seq;
            let (from, to) = (start[dir as usize], start[dir as usize + 1]);
            for &name_index in &order[from as usize..to as usize] {
                let name = self.names[name_index as usize];
                // The reference must mean this generation of the directory.
                if name.parent_seq != 0 && dir_seq != 0 && name.parent_seq != dir_seq {
                    continue;
                }
                let rec = &mut self.recs[name.rec as usize];
                if rec.fl & F_USED == 0 {
                    continue;
                }
                let is_dir = rec.fl & F_DIR != 0;
                let seen = rec.fl & F_VISITED != 0;
                // A folder has exactly one place. A second one (or a loop in
                // damaged parent links) is ignored; this also ends cycles.
                if is_dir && seen {
                    continue;
                }
                rec.fl |= F_VISITED;
                // A file with several names (hard links) is counted once:
                // under the first name stored in its record. If that name
                // has not turned up yet, the first name met stands in for
                // it and is demoted later, should the real one appear.
                let is_primary = name.primary != 0 && rec.fl & F_PRIMARY_DONE == 0;
                let stand_in = !is_dir && !is_primary && !seen;
                if is_primary {
                    rec.fl |= F_PRIMARY_DONE;
                }
                let mut f = 0u16;
                if is_dir {
                    f |= flags::DIR;
                } else if !is_primary && !stand_in {
                    f |= flags::HARDLINK;
                }
                for (bit, flag) in [
                    (F_COMPRESSED, flags::COMPRESSED),
                    (F_SPARSE, flags::SPARSE),
                    (F_HIDDEN, flags::HIDDEN),
                    (F_SYSTEM, flags::SYSTEM),
                    (F_SURROGATE, flags::REPARSE),
                ] {
                    if rec.fl & bit != 0 {
                        f |= flag;
                    }
                }
                if !is_dir && rec.fl & F_OFFLINE != 0 {
                    f |= flags::OFFLINE;
                }
                // $MFT, $LogFile and friends occupy real space; show them as
                // what they are.
                if dir == ROOT_RECORD && name.rec < 16 {
                    f |= flags::HIDDEN | flags::SYSTEM;
                }
                let bytes = &self.text[name.off as usize..name.off as usize + name.len as usize];
                let text = std::str::from_utf8(bytes).unwrap_or("?");
                let node = tree.add(dir_node, text, f, rec.size, rec.alloc, rec.mtime);
                if is_dir && rec.fl & F_SURROGATE == 0 {
                    stack.push((name.rec, node));
                }
                if stand_in {
                    stand_ins.push((name.rec, node));
                }
                added += 1;
                if added.is_multiple_of(65_536) && progress.cancel.load(Ordering::Relaxed) {
                    return Err(CANCELLED.into());
                }
            }
        }
        for (rec, node) in stand_ins {
            if self.recs[rec as usize].fl & F_PRIMARY_DONE != 0 {
                tree.mark_hardlink(node);
            }
        }
        let dropped = self
            .recs
            .iter()
            .filter(|r| r.fl & (F_USED | F_HAS_NAME | F_VISITED) == F_USED | F_HAS_NAME)
            .count() as u64;
        drop(self);
        tree.aggregate();
        tree.shrink_to_fit();
        Ok(MftOutput {
            tree,
            records: n as u64,
            dropped,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::ROOT;

    // ------------------------------------------------- a tiny NTFS builder

    /// An in-memory volume that insists on sector-aligned requests, as a
    /// real volume handle does.
    struct MemVolume {
        data: Vec<u8>,
        sector: usize,
        reads: usize,
        largest: usize,
    }

    impl MemVolume {
        fn new(data: Vec<u8>, sector: usize) -> Self {
            MemVolume {
                data,
                sector,
                reads: 0,
                largest: 0,
            }
        }
    }

    impl VolumeIo for MemVolume {
        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<()> {
            if !offset.is_multiple_of(self.sector as u64) || !buf.len().is_multiple_of(self.sector)
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "unaligned read",
                ));
            }
            let end = offset
                .checked_add(buf.len() as u64)
                .filter(|&e| e <= self.data.len() as u64)
                .ok_or(std::io::ErrorKind::UnexpectedEof)?;
            buf.copy_from_slice(&self.data[offset as usize..end as usize]);
            self.reads += 1;
            self.largest = self.largest.max(buf.len());
            Ok(())
        }
    }

    const IN_USE: u16 = 0x01;
    const DIRECTORY: u16 = 0x02;
    const UNIX_2020: i64 = 1_577_836_800;

    fn filetime(unix: i64) -> u64 {
        (unix as u64 + 11_644_473_600) * 10_000_000
    }

    fn encode_runs(runs: &[(u64, u64)]) -> Vec<u8> {
        // (lcn, length in clusters)
        let mut out = Vec::new();
        let mut prev = 0i64;
        for &(lcn, len) in runs {
            let delta = lcn as i64 - prev;
            prev = lcn as i64;
            let len_bytes = (1..=8).find(|&n| n == 8 || len < 1u64 << (8 * n)).unwrap();
            let off_bytes = (1..=8)
                .find(|&n| {
                    n == 8 || (-(1i64 << (8 * n - 1))..(1i64 << (8 * n - 1))).contains(&delta)
                })
                .unwrap();
            out.push((off_bytes << 4 | len_bytes) as u8);
            out.extend_from_slice(&len.to_le_bytes()[..len_bytes]);
            out.extend_from_slice(&delta.to_le_bytes()[..off_bytes]);
        }
        out.push(0);
        out
    }

    fn pad8(v: &mut Vec<u8>) {
        while !v.len().is_multiple_of(8) {
            v.push(0);
        }
    }

    /// Builds one FILE record attribute by attribute.
    #[derive(Clone)]
    struct Rec {
        flags: u16,
        seq: u16,
        base: u64,
        attrs: Vec<u8>,
        next_id: u16,
    }

    impl Rec {
        fn new(flags: u16, seq: u16) -> Self {
            Rec {
                flags,
                seq,
                base: 0,
                attrs: Vec::new(),
                next_id: 0,
            }
        }
        fn file(seq: u16) -> Self {
            Rec::new(IN_USE, seq)
        }
        fn dir(seq: u16) -> Self {
            Rec::new(IN_USE | DIRECTORY, seq)
        }
        fn extension_of(base: u64, base_seq: u16) -> Self {
            let mut r = Rec::new(IN_USE, 1);
            r.base = base | (base_seq as u64) << 48;
            r
        }

        fn resident(mut self, ty: u32, name: &str, value: &[u8], flags: u16) -> Self {
            let name16: Vec<u16> = name.encode_utf16().collect();
            let mut a = vec![0u8; 0x18];
            for c in &name16 {
                a.extend_from_slice(&c.to_le_bytes());
            }
            pad8(&mut a);
            let value_off = a.len();
            a.extend_from_slice(value);
            pad8(&mut a);
            a[0..4].copy_from_slice(&ty.to_le_bytes());
            let len = a.len() as u32;
            a[4..8].copy_from_slice(&len.to_le_bytes());
            a[8] = 0;
            a[9] = name16.len() as u8;
            a[0x0A..0x0C].copy_from_slice(&0x18u16.to_le_bytes());
            a[0x0C..0x0E].copy_from_slice(&flags.to_le_bytes());
            a[0x0E..0x10].copy_from_slice(&self.next_id.to_le_bytes());
            a[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
            a[0x14..0x16].copy_from_slice(&(value_off as u16).to_le_bytes());
            self.next_id += 1;
            self.attrs.extend_from_slice(&a);
            self
        }

        /// `total` = the "clusters really in use" field of compressed and
        /// sparse streams (makes the header 0x48 bytes long).
        #[allow(clippy::too_many_arguments)]
        fn non_resident(
            mut self,
            ty: u32,
            name: &str,
            vcn: (u64, u64),
            runs: &[u8],
            sizes: (u64, u64),
            flags: u16,
            unit: u16,
            total: Option<u64>,
        ) -> Self {
            let name16: Vec<u16> = name.encode_utf16().collect();
            let header = if total.is_some() { 0x48 } else { 0x40 };
            let mut a = vec![0u8; header];
            for c in &name16 {
                a.extend_from_slice(&c.to_le_bytes());
            }
            pad8(&mut a);
            let run_off = a.len();
            a.extend_from_slice(runs);
            pad8(&mut a);
            a[0..4].copy_from_slice(&ty.to_le_bytes());
            let len = a.len() as u32;
            a[4..8].copy_from_slice(&len.to_le_bytes());
            a[8] = 1;
            a[9] = name16.len() as u8;
            a[0x0A..0x0C].copy_from_slice(&(header as u16).to_le_bytes());
            a[0x0C..0x0E].copy_from_slice(&flags.to_le_bytes());
            a[0x0E..0x10].copy_from_slice(&self.next_id.to_le_bytes());
            a[0x10..0x18].copy_from_slice(&vcn.0.to_le_bytes());
            a[0x18..0x20].copy_from_slice(&vcn.1.to_le_bytes());
            a[0x20..0x22].copy_from_slice(&(run_off as u16).to_le_bytes());
            a[0x22..0x24].copy_from_slice(&unit.to_le_bytes());
            a[0x28..0x30].copy_from_slice(&sizes.0.to_le_bytes()); // allocated
            a[0x30..0x38].copy_from_slice(&sizes.1.to_le_bytes()); // real
            a[0x38..0x40].copy_from_slice(&sizes.1.to_le_bytes()); // initialized
            if let Some(t) = total {
                a[0x40..0x48].copy_from_slice(&t.to_le_bytes());
            }
            self.next_id += 1;
            self.attrs.extend_from_slice(&a);
            self
        }

        fn std_info(self, mtime_unix: i64, attrs: u32) -> Self {
            let mut v = vec![0u8; 0x48];
            for off in [0x00, 0x08, 0x10, 0x18] {
                v[off..off + 8].copy_from_slice(&filetime(mtime_unix).to_le_bytes());
            }
            // The creation time differs, to prove the right field is read.
            v[0..8].copy_from_slice(&filetime(mtime_unix - 86_400).to_le_bytes());
            v[0x20..0x24].copy_from_slice(&attrs.to_le_bytes());
            v[0x34..0x38].copy_from_slice(&0x101u32.to_le_bytes()); // security id
            self.resident(ATTR_STANDARD_INFORMATION, "", &v, 0)
        }

        fn name(self, parent: u64, parent_seq: u16, name: &str, namespace: u8) -> Self {
            let name16: Vec<u16> = name.encode_utf16().collect();
            self.name16(parent, parent_seq, &name16, namespace)
        }

        fn name16(self, parent: u64, parent_seq: u16, name16: &[u16], namespace: u8) -> Self {
            let mut v = vec![0u8; 0x42];
            let reference = parent | (parent_seq as u64) << 48;
            v[0..8].copy_from_slice(&reference.to_le_bytes());
            // Sizes in $FILE_NAME are stale on real volumes; make them wrong.
            v[0x28..0x30].copy_from_slice(&777_777u64.to_le_bytes());
            v[0x30..0x38].copy_from_slice(&777_777u64.to_le_bytes());
            v[0x40] = name16.len() as u8;
            v[0x41] = namespace;
            for c in name16 {
                v.extend_from_slice(&c.to_le_bytes());
            }
            self.resident(ATTR_FILE_NAME, "", &v, 0)
        }

        fn data_resident(self, stream: &str, len: usize) -> Self {
            self.resident(ATTR_DATA, stream, &vec![0xAB; len], 0)
        }

        /// A plain non-resident stream with made-up clusters.
        fn data(self, stream: &str, allocated: u64, real: u64) -> Self {
            let clusters = (allocated / 4096).max(1);
            let runs = encode_runs(&[(40, clusters)]);
            self.non_resident(
                ATTR_DATA,
                stream,
                (0, clusters - 1),
                &runs,
                (allocated, real),
                0,
                0,
                None,
            )
        }

        fn reparse(self, tag: u32) -> Self {
            let mut v = tag.to_le_bytes().to_vec();
            v.extend_from_slice(&[0u8; 12]);
            self.resident(ATTR_REPARSE_POINT, "", &v, 0)
        }

        fn build(&self, record_size: usize, number: u32) -> Vec<u8> {
            let sectors = record_size / 512;
            let usa_off = 0x30usize;
            let first_attr = (usa_off + (sectors + 1) * 2).div_ceil(8) * 8;
            let used = first_attr + self.attrs.len() + 8;
            assert!(used <= record_size, "record {number} is too full");
            let mut r = vec![0u8; record_size];
            r[0..4].copy_from_slice(b"FILE");
            r[4..6].copy_from_slice(&(usa_off as u16).to_le_bytes());
            r[6..8].copy_from_slice(&(sectors as u16 + 1).to_le_bytes());
            r[0x10..0x12].copy_from_slice(&self.seq.to_le_bytes());
            r[0x12..0x14].copy_from_slice(&1u16.to_le_bytes());
            r[0x14..0x16].copy_from_slice(&(first_attr as u16).to_le_bytes());
            r[0x16..0x18].copy_from_slice(&self.flags.to_le_bytes());
            r[0x18..0x1C].copy_from_slice(&(used as u32).to_le_bytes());
            r[0x1C..0x20].copy_from_slice(&(record_size as u32).to_le_bytes());
            r[0x20..0x28].copy_from_slice(&self.base.to_le_bytes());
            r[0x28..0x2A].copy_from_slice(&self.next_id.to_le_bytes());
            r[0x2C..0x30].copy_from_slice(&number.to_le_bytes());
            r[first_attr..first_attr + self.attrs.len()].copy_from_slice(&self.attrs);
            let end = first_attr + self.attrs.len();
            r[end..end + 4].copy_from_slice(&ATTR_END.to_le_bytes());
            // Fill the slack with a pattern: old data that must not be read.
            for (i, b) in r[used..].iter_mut().enumerate() {
                *b = 0xE0 | (i as u8 & 0x0F);
            }
            protect(&mut r, 0x4D00 | (number as u16 & 0xFF));
            r
        }
    }

    /// Applies the update sequence protection to a finished record.
    fn protect(r: &mut [u8], check: u16) {
        let usa_off = u16::from_le_bytes([r[4], r[5]]) as usize;
        let count = u16::from_le_bytes([r[6], r[7]]) as usize;
        r[usa_off..usa_off + 2].copy_from_slice(&check.to_le_bytes());
        for i in 1..count {
            let p = i * 512 - 2;
            let (a, b) = (r[p], r[p + 1]);
            r[usa_off + i * 2] = a;
            r[usa_off + i * 2 + 1] = b;
            r[p..p + 2].copy_from_slice(&check.to_le_bytes());
        }
    }

    /// Undoes [`protect`], for tests that edit a finished record.
    fn unprotect(r: &mut [u8]) {
        assert!(apply_fixup(r));
    }

    /// How record 0 describes the fragments of the MFT.
    #[derive(Clone, Copy, PartialEq)]
    enum Split {
        /// All runs in record 0.
        None,
        /// Record 0 holds the first fragment; the others are in the given
        /// extension record, named by a resident attribute list.
        ResidentList(u32),
        /// The same with the attribute list in a cluster of its own.
        NonResidentList(u32, u64),
        /// Every further fragment in an extension record of its own
        /// (fragment i + 1 in the i-th record of the list).
        Chain(&'static [u32]),
    }

    struct Layout {
        sector: usize,
        cluster: usize,
        record: usize,
        total_clusters: u64,
        /// (first cluster, clusters) of each fragment of the MFT.
        frags: Vec<(u64, u64)>,
        split: Split,
        /// Encode the record size as a negative exponent in the boot sector.
        record_exponent: bool,
    }

    impl Layout {
        fn standard() -> Layout {
            Layout {
                sector: 512,
                cluster: 4096,
                record: 1024,
                total_clusters: 64,
                // 16 + 12 + 8 = 36 records in three fragments, out of order.
                frags: vec![(4, 4), (20, 3), (10, 2)],
                split: Split::None,
                record_exponent: true,
            }
        }

        fn capacity(&self) -> usize {
            self.frags.iter().map(|f| f.1 as usize).sum::<usize>() * self.cluster / self.record
        }

        /// Copies `bytes` to virtual offset `voff` of the MFT.
        fn write_virtual(&self, image: &mut [u8], voff: usize, bytes: &[u8]) {
            for (i, b) in bytes.iter().enumerate() {
                let pos = voff + i;
                let mut vcn = pos / self.cluster;
                let mut placed = false;
                for &(lcn, len) in &self.frags {
                    if vcn < len as usize {
                        image[(lcn as usize + vcn) * self.cluster + pos % self.cluster] = *b;
                        placed = true;
                        break;
                    }
                    vcn -= len as usize;
                }
                assert!(placed, "record outside the MFT");
            }
        }

        fn boot(&self) -> Vec<u8> {
            let mut b = vec![0u8; self.sector.max(512)];
            b[3..11].copy_from_slice(b"NTFS    ");
            b[0x0B..0x0D].copy_from_slice(&(self.sector as u16).to_le_bytes());
            b[0x0D] = (self.cluster / self.sector) as u8;
            let sectors = self.total_clusters * (self.cluster / self.sector) as u64;
            b[0x28..0x30].copy_from_slice(&sectors.to_le_bytes());
            b[0x30..0x38].copy_from_slice(&self.frags[0].0.to_le_bytes());
            b[0x38..0x40].copy_from_slice(&2u64.to_le_bytes());
            b[0x40] = if self.record_exponent {
                (-(self.record.trailing_zeros() as i8)) as u8
            } else {
                assert!(self.record.is_multiple_of(self.cluster));
                (self.record / self.cluster) as u8
            };
            b[510] = 0x55;
            b[511] = 0xAA;
            b
        }

        /// The records that describe the MFT itself: record 0 and, depending
        /// on `split`, its extension records.
        fn mft_records(&self) -> Vec<(u32, Rec)> {
            let total: u64 = self.frags.iter().map(|f| f.1).sum();
            let bytes = total * self.cluster as u64;
            let base = Rec::file(1).std_info(UNIX_2020, 0x06).name(5, 5, "$MFT", 3);
            let piece = |rec: Rec, from: usize, to: usize| {
                let vcn0: u64 = self.frags[..from].iter().map(|f| f.1).sum();
                let len: u64 = self.frags[from..to].iter().map(|f| f.1).sum();
                // Only the piece at VCN 0 carries the sizes.
                let sizes = if from == 0 { (bytes, bytes) } else { (0, 0) };
                rec.non_resident(
                    ATTR_DATA,
                    "",
                    (vcn0, vcn0 + len - 1),
                    &encode_runs(&self.frags[from..to]),
                    sizes,
                    0,
                    0,
                    None,
                )
            };
            let n = self.frags.len();
            match self.split {
                Split::None => vec![(0, piece(base, 0, n))],
                Split::ResidentList(ext) => vec![
                    (
                        0,
                        piece(
                            base.resident(ATTR_ATTRIBUTE_LIST, "", &self.attr_list(), 0),
                            0,
                            1,
                        ),
                    ),
                    (ext, piece(Rec::extension_of(0, 1), 1, n)),
                ],
                Split::NonResidentList(ext, lcn) => {
                    let with_list = base.non_resident(
                        ATTR_ATTRIBUTE_LIST,
                        "",
                        (0, 0),
                        &encode_runs(&[(lcn, 1)]),
                        (self.cluster as u64, self.attr_list().len() as u64),
                        0,
                        0,
                        None,
                    );
                    vec![
                        (0, piece(with_list, 0, 1)),
                        (ext, piece(Rec::extension_of(0, 1), 1, n)),
                    ]
                }
                Split::Chain(exts) => {
                    assert_eq!(exts.len(), n - 1);
                    let mut out = vec![(
                        0,
                        piece(
                            base.resident(ATTR_ATTRIBUTE_LIST, "", &self.attr_list(), 0),
                            0,
                            1,
                        ),
                    )];
                    for i in 1..n {
                        out.push((exts[i - 1], piece(Rec::extension_of(0, 1), i, i + 1)));
                    }
                    out
                }
            }
        }

        /// The contents of record 0's `$ATTRIBUTE_LIST`.
        fn attr_list(&self) -> Vec<u8> {
            let entry = |ty: u32, vcn: u64, record: u32| {
                let mut e = vec![0u8; 0x20];
                e[0..4].copy_from_slice(&ty.to_le_bytes());
                e[4..6].copy_from_slice(&0x20u16.to_le_bytes());
                e[7] = 0x1A;
                e[8..16].copy_from_slice(&vcn.to_le_bytes());
                let reference = record as u64 | 1u64 << 48;
                e[0x10..0x18].copy_from_slice(&reference.to_le_bytes());
                e
            };
            let vcn_of = |i: usize| -> u64 { self.frags[..i].iter().map(|f| f.1).sum() };
            let mut list = entry(ATTR_STANDARD_INFORMATION, 0, 0);
            list.extend(entry(ATTR_FILE_NAME, 0, 0));
            match self.split {
                Split::None => {}
                Split::ResidentList(ext) | Split::NonResidentList(ext, _) => {
                    list.extend(entry(ATTR_DATA, 0, 0));
                    list.extend(entry(ATTR_DATA, vcn_of(1), ext));
                }
                Split::Chain(exts) => {
                    // Deliberately not in VCN order.
                    for i in (1..self.frags.len()).rev() {
                        list.extend(entry(ATTR_DATA, vcn_of(i), exts[i - 1]));
                    }
                    list.extend(entry(ATTR_DATA, 0, 0));
                }
            }
            list
        }

        /// Lays out a complete volume image.
        fn image(&self, records: &[(u32, Rec)]) -> Vec<u8> {
            let mut image = vec![0u8; self.total_clusters as usize * self.cluster];
            // Free space is not zero on a real disk.
            for (i, b) in image.iter_mut().enumerate() {
                *b = (i as u8).wrapping_mul(31) ^ 0x5A;
            }
            // Unused MFT records are zero-filled (never used) by default.
            let zero = vec![0u8; self.record];
            for number in 0..self.capacity() {
                self.write_virtual(&mut image, number * self.record, &zero);
            }
            let boot = self.boot();
            image[..boot.len()].copy_from_slice(&boot);
            if let Split::NonResidentList(_, lcn) = self.split {
                let list = self.attr_list();
                let at = lcn as usize * self.cluster;
                image[at..at + list.len()].copy_from_slice(&list);
            }
            let mut all = self.mft_records();
            all.extend(records.iter().cloned());
            for (number, rec) in &all {
                assert!((*number as usize) < self.capacity());
                let bytes = rec.build(self.record, *number);
                self.write_virtual(&mut image, *number as usize * self.record, &bytes);
            }
            image
        }
    }

    // ------------------------------------------------------- the test volume

    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    const DEEP_RECORD: u32 = 27;

    /// The records of the test volume (everything except the MFT's own).
    fn sample_records() -> Vec<(u32, Rec)> {
        let meta = |name: &str, alloc: u64| {
            Rec::file(1)
                .std_info(UNIX_2020, HIDDEN | SYSTEM)
                .name(5, 5, name, 3)
                .data("", alloc, alloc)
        };
        let surrogates: Vec<u16> = "p\u{1F600}.txt".encode_utf16().collect();
        vec![
            (1, meta("$MFTMirr", 4096)),
            (2, meta("$LogFile", 65536)),
            // The root directory is its own parent.
            (
                5,
                Rec::dir(5)
                    .std_info(UNIX_2020 + 5, HIDDEN | SYSTEM)
                    .name(5, 5, ".", 3),
            ),
            // $BadClus: the named stream covers the volume but uses nothing.
            (
                8,
                Rec::file(8)
                    .std_info(UNIX_2020, HIDDEN | SYSTEM)
                    .name(5, 5, "$BadClus", 3)
                    .data_resident("", 0)
                    .data("$Bad", 64 * 4096, 64 * 4096),
            ),
            (
                16,
                Rec::dir(1)
                    .std_info(UNIX_2020 + 16, 0)
                    .name(5, 5, "Docs", 1),
            ),
            // Small file: the data is inside the record.
            (
                17,
                Rec::file(1)
                    .std_info(UNIX_2020 + 17, 0)
                    .name(16, 1, "report.txt", 3)
                    .data_resident("", 300),
            ),
            (
                18,
                Rec::file(3)
                    .std_info(UNIX_2020 + 18, 0)
                    .name(16, 1, "movie.mkv", 3)
                    .data("", 8192, 5000),
            ),
            // A long name with its 8.3 alias: one file, one entry.
            (
                19,
                Rec::file(1)
                    .std_info(UNIX_2020 + 19, 0)
                    .name(5, 5, "LONGFI~1.TXT", 2)
                    .name(5, 5, "long file name.txt", 1)
                    .data("", 12288, 10_000),
            ),
            // Two hard links in different folders.
            (
                20,
                Rec::file(1)
                    .std_info(UNIX_2020 + 20, 0)
                    .name(16, 1, "one.bin", 1)
                    .name(5, 5, "two.bin", 1)
                    .data("", 4096, 4000),
            ),
            // NTFS compression: 60000 bytes in 16384 bytes of clusters.
            (
                21,
                Rec::file(1)
                    .std_info(UNIX_2020 + 21, 0x800)
                    .name(5, 5, "packed.log", 3)
                    .non_resident(
                        ATTR_DATA,
                        "",
                        (0, 15),
                        &encode_runs(&[(40, 4)]),
                        (65536, 60_000),
                        0x0001,
                        4,
                        Some(16384),
                    ),
            ),
            // CompactOS (WOF): the main stream is a hole, the data is in a
            // named stream. A normal file of 100000 bytes using 40960.
            (
                22,
                Rec::file(1)
                    .std_info(UNIX_2020 + 22, 0x200)
                    .name(5, 5, "system.dll", 3)
                    .reparse(REPARSE_TAG_WOF)
                    .non_resident(
                        ATTR_DATA,
                        "",
                        (0, 24),
                        &[0x01, 0x19, 0x00],
                        (102_400, 100_000),
                        0x8000,
                        0,
                        Some(0),
                    )
                    .data("WofCompressedData", 40_960, 40_000),
            ),
            // A junction.
            (
                23,
                Rec::dir(1)
                    .std_info(UNIX_2020 + 23, 0x400)
                    .name(5, 5, "Link", 3)
                    .reparse(0xA000_0003),
            ),
            // Deleted: the record still holds the old contents.
            (
                24,
                Rec::new(0, 7)
                    .std_info(UNIX_2020, 0)
                    .name(5, 5, "gone.txt", 3)
                    .data("", 4096, 4096),
            ),
            // A fragmented file: its $DATA lives in extension records 30 and
            // 31, and it is stored before its parent folder (27).
            (
                25,
                Rec::file(2)
                    .std_info(UNIX_2020 + 25, 0)
                    .name(DEEP_RECORD as u64, 4, "big.iso", 3)
                    .resident(ATTR_ATTRIBUTE_LIST, "", &[0u8; 0x60], 0),
            ),
            // An orphan: its parent record is not in use.
            (
                26,
                Rec::file(1)
                    .std_info(UNIX_2020, 0)
                    .name(24, 7, "orphan.txt", 3)
                    .data("", 4096, 100),
            ),
            (
                DEEP_RECORD,
                Rec::dir(4)
                    .std_info(UNIX_2020 + 27, 0)
                    .name(16, 1, "Deep", 3),
            ),
            (
                28,
                Rec::file(1)
                    .std_info(UNIX_2020 + 28, HIDDEN)
                    .name16(DEEP_RECORD as u64, 4, &surrogates, 1)
                    .data_resident("", 5)
                    // An alternate data stream counts on disk, not in the size.
                    .data("Zone.Identifier", 4096, 26),
            ),
            // A cloud file that is not downloaded.
            (
                29,
                Rec::file(1)
                    .std_info(UNIX_2020 + 29, 0x0040_0000 | 0x200)
                    .name(5, 5, "cloud.docx", 3)
                    .reparse(0x9000_701A)
                    .non_resident(
                        ATTR_DATA,
                        "",
                        (0, 1),
                        &[0x01, 0x02, 0x00],
                        (8192, 5000),
                        0x8000,
                        0,
                        Some(0),
                    ),
            ),
            (
                30,
                Rec::extension_of(25, 2).non_resident(
                    ATTR_DATA,
                    "",
                    (0, 23),
                    &encode_runs(&[(40, 8), (30, 4)]),
                    (131_072, 100_000),
                    0,
                    0,
                    None,
                ),
            ),
            // The second piece of the same stream: its size fields are not valid.
            (
                31,
                Rec::extension_of(25, 2).non_resident(
                    ATTR_DATA,
                    "",
                    (24, 31),
                    &encode_runs(&[(50, 4)]),
                    (999_999_488, 999_999_999),
                    0,
                    0,
                    None,
                ),
            ),
            // The parent reference names an older generation of "Docs".
            (
                32,
                Rec::file(1)
                    .std_info(UNIX_2020, 0)
                    .name(16, 9, "stale.txt", 3)
                    .data("", 4096, 100),
            ),
            // A symbolic link to a file.
            (
                33,
                Rec::file(1)
                    .std_info(UNIX_2020 + 33, 0x400)
                    .name(DEEP_RECORD as u64, 4, "sym.txt", 3)
                    .reparse(0xA000_000C)
                    .data_resident("", 0),
            ),
            (
                34,
                Rec::file(1)
                    .std_info(UNIX_2020 + 34, 0)
                    .name(5, 5, "ünï-日本.TXT", 1)
                    .data("", 4096, 1),
            ),
            // An extension record whose base is long gone.
            (35, Rec::extension_of(24, 3).data("", 8192, 8192)),
        ]
    }

    type Row = (String, u16, u64, u64, i64);

    /// Every node as (path, flags, size, size on disk, mtime), sorted.
    fn rows(tree: &Tree) -> Vec<Row> {
        let mut out = Vec::new();
        for (i, n) in tree.nodes().iter().enumerate().skip(1) {
            assert!((n.parent as usize) < i, "parents come first");
            out.push((tree.path(i as u32), n.flags, n.size, n.alloc, n.mtime));
        }
        out.sort();
        out
    }

    fn expected_rows(mft_bytes: u64) -> Vec<Row> {
        const HS: u16 = flags::HIDDEN | flags::SYSTEM;
        let t = UNIX_2020;
        let big = 131_072;
        // Folder totals.
        let deep = (100_000 + 5, big + 4096);
        let docs = (deep.0 + 300 + 5000 + 4000, deep.1 + 8192 + 4096);
        let files_in_root = [
            (mft_bytes, mft_bytes),
            (4096, 4096),
            (65536, 65536),
            (0, 0),
            (10_000, 12288),
            (60_000, 16384),
            (100_000, 40_960),
            (5000, 0),
            (1, 4096),
        ];
        let root = (
            docs.0 + files_in_root.iter().map(|f| f.0).sum::<u64>(),
            docs.1 + files_in_root.iter().map(|f| f.1).sum::<u64>(),
        );
        let d = flags::DIR;
        let mut rows: Vec<Row> = vec![
            ("X:\\".into(), d | flags::ROOT, root.0, root.1, t + 34),
            ("X:\\$MFT".into(), HS, mft_bytes, mft_bytes, t),
            ("X:\\$MFTMirr".into(), HS, 4096, 4096, t),
            ("X:\\$LogFile".into(), HS, 65536, 65536, t),
            ("X:\\$BadClus".into(), HS, 0, 0, t),
            ("X:\\Docs".into(), d, docs.0, docs.1, t + 33),
            ("X:\\Docs\\report.txt".into(), 0, 300, 0, t + 17),
            ("X:\\Docs\\movie.mkv".into(), 0, 5000, 8192, t + 18),
            ("X:\\long file name.txt".into(), 0, 10_000, 12288, t + 19),
            ("X:\\Docs\\one.bin".into(), 0, 4000, 4096, t + 20),
            ("X:\\two.bin".into(), flags::HARDLINK, 0, 0, t + 20),
            (
                "X:\\packed.log".into(),
                flags::COMPRESSED,
                60_000,
                16384,
                t + 21,
            ),
            ("X:\\system.dll".into(), 0, 100_000, 40_960, t + 22),
            ("X:\\Link".into(), d | flags::REPARSE, 0, 0, t + 23),
            ("X:\\Docs\\Deep".into(), d, deep.0, deep.1, t + 33),
            ("X:\\Docs\\Deep\\big.iso".into(), 0, 100_000, big, t + 25),
            (
                "X:\\Docs\\Deep\\p\u{1F600}.txt".into(),
                flags::HIDDEN,
                5,
                4096,
                t + 28,
            ),
            (
                "X:\\cloud.docx".into(),
                flags::OFFLINE | flags::SPARSE,
                5000,
                0,
                t + 29,
            ),
            (
                "X:\\Docs\\Deep\\sym.txt".into(),
                flags::REPARSE,
                0,
                0,
                t + 33,
            ),
            ("X:\\ünï-日本.TXT".into(), 0, 1, 4096, t + 34),
        ];
        rows.sort();
        rows
    }

    fn run(
        image: Vec<u8>,
        sector: usize,
        threads: usize,
        chunk: usize,
    ) -> Result<MftOutput, String> {
        let mut vol = MemVolume::new(image, sector);
        scan_with(&mut vol, "X:\\", threads, chunk, &Progress::default())
    }

    fn assert_rows(actual: &[Row], expected: &[Row]) {
        for (a, e) in actual.iter().zip(expected) {
            assert_eq!(a, e);
        }
        assert_eq!(actual.len(), expected.len());
    }

    // ------------------------------------------------------------ the tests

    #[test]
    fn whole_pipeline_on_a_fragmented_mft() {
        let layout = Layout::standard();
        let image = layout.image(&sample_records());
        let expected = expected_rows(9 * 4096);
        // One thread, several threads, one big read, many small reads: the
        // result is always the same tree.
        for (threads, chunk) in [
            (1, DEFAULT_CHUNK),
            (1, 4096),
            (4, 4096),
            (3, 8192),
            (4, 1 << 16),
        ] {
            let progress = Progress::default();
            let mut vol = MemVolume::new(image.clone(), 512);
            let out = scan_with(&mut vol, "X:\\", threads, chunk, &progress).unwrap();
            assert_rows(&rows(&out.tree), &expected);
            assert_eq!(out.records, 36);
            assert_eq!(out.dropped, 2, "orphan.txt and stale.txt");
            let t = &out.tree;
            let root = t.roots()[0];
            assert_eq!(t.node(root).files, 15);
            assert_eq!(t.node(root).dirs, 3);
            assert_eq!(t.node(ROOT).size, t.node(root).size);
            assert_eq!(progress.total_hint.load(Ordering::Relaxed), 36);
            // 17 file records and 4 folders are in use (orphans included).
            assert_eq!(progress.files.load(Ordering::Relaxed), 17);
            assert_eq!(progress.dirs.load(Ordering::Relaxed), 4);
            assert!(!progress.current.lock().unwrap().is_empty());
            if chunk == DEFAULT_CHUNK {
                // boot + record 0 + one read per fragment
                assert_eq!(vol.reads, 2 + 3);
                assert_eq!(vol.largest, 4 * 4096);
            }
        }
        // The extension of the big file is found through the tree as well.
        let out = run(image, 512, 2, 4096).unwrap();
        let t = &out.tree;
        let iso = (1..t.len() as u32)
            .find(|&i| t.name(i) == "big.iso")
            .unwrap();
        assert_eq!(t.ext_name(t.node(iso).ext), "iso");
        assert_eq!(t.path(iso), "X:\\Docs\\Deep\\big.iso");
    }

    #[test]
    fn mft_run_list_continues_in_extension_records() {
        // Record 0 only describes the first fragment. The attribute list is
        // resident or in a cluster of its own; in the last variant the
        // extension records form a chain in which each one is only reachable
        // through the runs the previous one supplied.
        let chain_frags = vec![(4, 3), (20, 1), (10, 5)]; // records 0..12, 12..16, 16..36
        for (split, frags) in [
            (Split::ResidentList(9), Layout::standard().frags),
            (Split::NonResidentList(9, 60), Layout::standard().frags),
            (Split::Chain(&[9, 12]), chain_frags),
        ] {
            let mut layout = Layout::standard();
            layout.split = split;
            layout.frags = frags;
            let image = layout.image(&sample_records());
            for (threads, chunk) in [(1, 4096), (3, 4096), (1, DEFAULT_CHUNK)] {
                let out = run(image.clone(), 512, threads, chunk).unwrap();
                assert_rows(&rows(&out.tree), &expected_rows(9 * 4096));
                assert_eq!(out.records, 36);
            }
            // Without an extension record the scan must fail cleanly instead
            // of returning a part of the volume.
            let exts: Vec<u32> = match split {
                Split::ResidentList(e) | Split::NonResidentList(e, _) => vec![e],
                Split::Chain(e) => e.to_vec(),
                Split::None => unreachable!(),
            };
            for ext in exts {
                let mut broken = image.clone();
                let mut garbage = vec![0u8; 1024];
                garbage[..4].copy_from_slice(b"BAAD");
                layout.write_virtual(&mut broken, ext as usize * 1024, &garbage);
                assert!(run(broken, 512, 1, 4096).is_err());
            }
            // A damaged attribute list as well.
            if let Split::NonResidentList(_, lcn) = split {
                let mut broken = image.clone();
                broken[lcn as usize * 4096 + 4] = 3; // entry length 3
                assert!(run(broken, 512, 1, 4096).is_err());
            }
        }
    }

    #[test]
    fn other_geometries() {
        // 4 KB records in 4 KB clusters (record size given in clusters).
        let mut layout = Layout::standard();
        layout.record = 4096;
        layout.record_exponent = false;
        layout.total_clusters = 128;
        layout.frags = vec![(4, 16), (64, 12), (30, 8)];
        let image = layout.image(&sample_records());
        let out = run(image, 512, 2, 8192).unwrap();
        assert_rows(&rows(&out.tree), &expected_rows(36 * 4096));

        // 1 KB records in 512-byte clusters with fragments of odd length:
        // records straddle fragment borders.
        let mut layout = Layout::standard();
        layout.cluster = 512;
        layout.record_exponent = false;
        layout.total_clusters = 512;
        layout.frags = vec![(16, 33), (100, 7), (60, 32)];
        let image = layout.image(&sample_records());
        for chunk in [1024, 4096, DEFAULT_CHUNK] {
            let out = run(image.clone(), 512, 2, chunk).unwrap();
            assert_rows(&rows(&out.tree), &expected_rows(72 * 512));
        }

        // 4 KB sectors: every request must be a multiple of 4096.
        let mut layout = Layout::standard();
        layout.sector = 4096;
        layout.record = 4096;
        layout.total_clusters = 128;
        layout.frags = vec![(4, 16), (64, 12), (30, 8)];
        let image = layout.image(&sample_records());
        let out = run(image, 4096, 2, 8192).unwrap();
        assert_rows(&rows(&out.tree), &expected_rows(36 * 4096));
    }

    #[test]
    fn boot_sector_parsing() {
        let layout = Layout::standard();
        let boot = layout.boot();
        let g = parse_boot(&boot).unwrap();
        assert_eq!(
            g,
            Geometry {
                bytes_per_sector: 512,
                cluster_size: 4096,
                total_clusters: 64,
                mft_lcn: 4,
                record_size: 1024,
            }
        );
        // Sectors per cluster as a negative exponent: 0xF4 = 2^12 sectors.
        let mut b = boot.clone();
        b[0x0D] = 0xF4;
        b[0x28..0x30].copy_from_slice(&(4096u64 * 100).to_le_bytes());
        let g = parse_boot(&b).unwrap();
        assert_eq!(g.cluster_size, 2 << 20);
        assert_eq!(g.total_clusters, 100);
        // Record size in clusters.
        let mut b = boot.clone();
        b[0x0D] = 1;
        b[0x40] = 2;
        assert_eq!(parse_boot(&b).unwrap().record_size, 1024);
        // 0xF4 = -12: 4 KB records.
        let mut b = boot.clone();
        b[0x40] = 0xF4;
        assert_eq!(parse_boot(&b).unwrap().record_size, 4096);

        let broken = |edit: &dyn Fn(&mut Vec<u8>)| {
            let mut b = boot.clone();
            edit(&mut b);
            parse_boot(&b).is_err()
        };
        assert!(broken(&|b| b[3..11].copy_from_slice(b"EXFAT   ")));
        assert!(broken(&|b| b[0x0B] = 1)); // 513 bytes per sector
        assert!(broken(&|b| b[0x0C] = 0)); // 0 bytes per sector
        assert!(broken(&|b| b[0x0D] = 0));
        assert!(broken(&|b| b[0x0D] = 3)); // not a power of two
        assert!(broken(&|b| b[0x0D] = 0x81)); // 2^127 sectors
        assert!(broken(&|b| b[0x28..0x30].fill(0)));
        assert!(broken(&|b| b[0x30..0x38].fill(0xFF))); // MFT outside
        assert!(broken(&|b| b[0x40] = 0));
        assert!(broken(&|b| b[0x40] = 0xFF)); // 2 bytes per record
        assert!(broken(&|b| b[0x40] = 3)); // 12 KB: not a power of two
        assert!(broken(&|b| b.truncate(0x40)));
        assert!(parse_boot(&[]).is_err());
    }

    #[test]
    fn run_lists() {
        let mut runs = Vec::new();
        // 0x18 clusters at 0x5634, then 0x30 clusters 0x100 before that.
        let data = [0x21, 0x18, 0x34, 0x56, 0x21, 0x30, 0x00, 0xFF, 0x00];
        decode_runs(&data, 0, 0x10000, &mut runs).unwrap();
        assert_eq!(
            runs,
            vec![
                Run {
                    vcn: 0,
                    lcn: 0x5634,
                    len: 0x18
                },
                Run {
                    vcn: 0x18,
                    lcn: 0x5534,
                    len: 0x30
                }
            ]
        );
        // The builder and the decoder agree, also for large numbers.
        let frags = [
            (1u64 << 40, 5u64),
            (7, 70_000),
            (1 << 33, 1),
            (128, 255),
            (127, 256),
        ];
        let mut runs = Vec::new();
        decode_runs(&encode_runs(&frags), 10, u64::MAX, &mut runs).unwrap();
        let back: Vec<(u64, u64)> = runs.iter().map(|r| (r.lcn, r.len)).collect();
        assert_eq!(back, frags);
        assert_eq!(runs[0].vcn, 10);
        assert_eq!(runs[2].vcn, 10 + 5 + 70_000);

        let fails = |data: &[u8], total: u64| decode_runs(data, 0, total, &mut Vec::new()).is_err();
        assert!(fails(&[], 100)); // no terminator
        assert!(fails(&[0x11, 0x05], 100)); // cut off
        assert!(fails(&[0x11, 0x05, 0x10], 100)); // no terminator after a run
        assert!(fails(&[0x01, 0x05, 0x00], 100)); // a hole
        assert!(fails(&[0x10, 0x05, 0x00], 100)); // no length
        assert!(fails(&[0x11, 0x00, 0x10, 0x00], 100)); // zero length
        assert!(fails(&[0x11, 0x05, 0xF0, 0x00], 100)); // negative cluster
        assert!(fails(&[0x11, 0x05, 0x60, 0x00], 100)); // beyond the volume
        assert!(fails(&[0x19, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0x10, 0x00], 100)); // 9-byte length
        assert!(!fails(&[0x11, 0x05, 0x5F, 0x00], 100)); // exactly to the end
        assert!(fails(
            &[0x88, 255, 255, 255, 255, 255, 255, 255, 255, 1, 0, 0, 0, 0, 0, 0, 0, 0],
            u64::MAX
        )); // length overflows
    }

    /// Scans the standard volume with one record replaced by `edit`ed bytes.
    fn with_edited_record(number: u32, edit: &dyn Fn(&mut Vec<u8>)) -> Result<MftOutput, String> {
        let layout = Layout::standard();
        let records = sample_records();
        let mut image = layout.image(&records);
        let rec = records.iter().find(|r| r.0 == number).unwrap();
        let mut bytes = rec.1.build(1024, number);
        unprotect(&mut bytes);
        edit(&mut bytes);
        if bytes.len() == 1024 && &bytes[0..4] == b"FILE" {
            protect(&mut bytes, 0x7777);
        }
        bytes.resize(1024, 0);
        layout.write_virtual(&mut image, number as usize * 1024, &bytes);
        run(image, 512, 2, 4096)
    }

    fn paths(out: &MftOutput) -> Vec<String> {
        rows(&out.tree).into_iter().map(|r| r.0).collect()
    }

    #[test]
    fn damaged_records_are_skipped_not_trusted() {
        const MOVIE: &str = "X:\\Docs\\movie.mkv";
        // Sanity: an edit that changes nothing keeps the file.
        let out = with_edited_record(18, &|_| {}).unwrap();
        assert!(paths(&out).contains(&MOVIE.to_string()));
        let total = out.tree.node(ROOT).size;

        // Offset of the first attribute in the 1 KB test records.
        const A: usize = 0x38;
        type Edit = Box<dyn Fn(&mut Vec<u8>)>;
        let cases: Vec<(&str, Edit)> = vec![
            ("BAAD magic", Box::new(|b| b[0..4].copy_from_slice(b"BAAD"))),
            ("zeroed record", Box::new(|b| b.fill(0))),
            ("not in use", Box::new(|b| b[0x16] = 0)),
            (
                "used size beyond the record",
                Box::new(|b| b[0x18..0x1C].copy_from_slice(&2000u32.to_le_bytes())),
            ),
            (
                "used size before the attributes",
                Box::new(|b| b[0x18..0x1C].copy_from_slice(&0x20u32.to_le_bytes())),
            ),
            (
                "first attribute beyond the record",
                Box::new(|b| b[0x14..0x16].copy_from_slice(&0x5000u16.to_le_bytes())),
            ),
            (
                "first attribute inside the header",
                Box::new(|b| b[0x14] = 0x10),
            ),
            ("attribute length 0", Box::new(|b| b[A + 4..A + 8].fill(0))),
            (
                "attribute length beyond the record",
                Box::new(|b| b[A + 4..A + 8].copy_from_slice(&0x1000u32.to_le_bytes())),
            ),
            (
                "attribute length overflows",
                Box::new(|b| b[A + 4..A + 8].copy_from_slice(&0xFFFF_FFF8u32.to_le_bytes())),
            ),
            ("attribute length not aligned", Box::new(|b| b[A + 4] += 3)),
            (
                "value offset outside",
                Box::new(|b| b[A + 0x14..A + 0x16].copy_from_slice(&0x400u16.to_le_bytes())),
            ),
            (
                "value length outside",
                Box::new(|b| b[A + 0x10..A + 0x14].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes())),
            ),
            ("unknown resident flag", Box::new(|b| b[A + 8] = 7)),
            (
                "attribute name outside",
                Box::new(|b| {
                    b[A + 9] = 200;
                    b[A + 0x0A] = 0xF0;
                }),
            ),
            (
                "no end marker",
                Box::new(|b| {
                    let used = u32::from_le_bytes(b[0x18..0x1C].try_into().unwrap()) as usize;
                    b[used - 8..used - 4].copy_from_slice(&0x100u32.to_le_bytes());
                }),
            ),
            (
                "file name longer than its attribute",
                Box::new(|b| {
                    // The second attribute is $FILE_NAME (after 0x60 bytes of $STANDARD_INFORMATION).
                    let name = A + 0x60;
                    assert_eq!(b[name], 0x30);
                    b[name + 0x18 + 0x40] = 250;
                }),
            ),
            (
                "run list offset outside",
                Box::new(|b| {
                    let data = A + 0x60 + 0x70;
                    assert_eq!(b[data], 0x80);
                    b[data + 0x20..data + 0x22].copy_from_slice(&0x300u16.to_le_bytes());
                }),
            ),
        ];
        for (what, edit) in cases {
            let out = with_edited_record(18, &*edit).unwrap_or_else(|e| panic!("{what}: {e}"));
            let p = paths(&out);
            assert!(!p.contains(&MOVIE.to_string()), "{what}");
            assert_eq!(p.len(), 19, "{what}: everything else is still there");
            assert_eq!(out.tree.node(ROOT).size, total - 5000, "{what}");
        }

        // A torn write: one sector of the record is from another generation.
        let layout = Layout::standard();
        let mut image = layout.image(&sample_records());
        let mut bytes = sample_records()
            .iter()
            .find(|r| r.0 == 18)
            .unwrap()
            .1
            .build(1024, 18);
        bytes[1022] ^= 0xFF;
        layout.write_virtual(&mut image, 18 * 1024, &bytes);
        let out = run(image, 512, 1, 4096).unwrap();
        assert!(!paths(&out).contains(&MOVIE.to_string()));

        // Wrong update sequence count or position.
        for (off, value) in [(6usize, 2u8), (6, 200), (4, 0xFE), (4, 0x10)] {
            let layout = Layout::standard();
            let mut image = layout.image(&sample_records());
            let mut bytes = sample_records()
                .iter()
                .find(|r| r.0 == 18)
                .unwrap()
                .1
                .build(1024, 18);
            bytes[off] = value;
            bytes[off + 1] = if off == 4 && value == 0xFE { 1 } else { 0 };
            layout.write_virtual(&mut image, 18 * 1024, &bytes);
            let out = run(image, 512, 1, 4096).unwrap();
            assert!(!paths(&out).contains(&MOVIE.to_string()));
        }

        // A size that cannot be true is not added to the totals.
        let out = with_edited_record(18, &|b| {
            let data = A + 0x60 + 0x70;
            b[data + 0x28..data + 0x30].copy_from_slice(&(1u64 << 60).to_le_bytes());
        })
        .unwrap();
        assert!(out.tree.node(ROOT).alloc < 64 * 4096 * 16);
        // A damaged folder takes its contents out of the tree, nothing else.
        let out = with_edited_record(16, &|b| b[0..4].copy_from_slice(b"BAAD")).unwrap();
        let p = paths(&out);
        assert!(p.iter().all(|x| !x.starts_with("X:\\Docs")));
        assert!(p.contains(&"X:\\two.bin".to_string()));
        // two.bin is now the only reachable name of that file and carries it.
        let row = rows(&out.tree)
            .into_iter()
            .find(|r| r.0 == "X:\\two.bin")
            .unwrap();
        assert_eq!((row.1, row.2, row.3), (0, 4000, 4096));
        assert_eq!(out.dropped, 2 + 6);
    }

    #[test]
    fn damaged_volume_structures_fail_cleanly() {
        let layout = Layout::standard();
        let good = layout.image(&sample_records());
        assert!(run(good.clone(), 512, 1, 4096).is_ok());
        let fails = |edit: &dyn Fn(&mut Vec<u8>)| {
            let mut image = good.clone();
            edit(&mut image);
            run(image, 512, 2, 4096).is_err()
        };
        let mft = 4 * 4096;
        let root = mft + 5 * 1024;
        // Not NTFS, MFT position wrong, MFT record 0 damaged.
        assert!(fails(&|i| i[3] = b'X'));
        assert!(fails(&|i| i[0x30] = 5));
        assert!(fails(&|i| i[mft..mft + 4].copy_from_slice(b"BAAD")));
        assert!(fails(&|i| i[mft + 0x16] = 0)); // $MFT not in use
        assert!(fails(&|i| i[mft + 510] ^= 1)); // fixup mismatch
                                                // Root directory missing or not a directory.
        assert!(fails(&|i| i[root..root + 4].fill(0)));
        assert!(fails(&|i| i[root + 0x16] = 1));
        // An image that ends in the middle of the MFT.
        assert!(fails(&|i| i.truncate(21 * 4096)));
        assert!(fails(&|i| i.truncate(100)));
        // The run list of the MFT points beyond the (claimed) volume.
        let mut l = Layout::standard();
        l.total_clusters = 80;
        l.frags = vec![(4, 4), (62, 3), (10, 2)];
        let mut image = l.image(&sample_records());
        assert!(run(image.clone(), 512, 1, 4096).is_ok());
        image[0x28..0x30].copy_from_slice(&(64u64 * 8).to_le_bytes());
        assert!(run(image, 512, 1, 4096).is_err());
    }

    #[test]
    fn parent_loops_and_duplicates() {
        let layout = Layout::standard();
        let mut records: Vec<(u32, Rec)> =
            sample_records().into_iter().filter(|r| r.0 < 16).collect();
        let file = |parent: u64, name: &str| {
            Rec::file(1)
                .std_info(UNIX_2020, 0)
                .name(parent, 0, name, 3)
                .data_resident("", 10)
        };
        records.extend([
            // Two folders that contain each other, with a file inside.
            (16, Rec::dir(1).name(17, 1, "A", 3)),
            (17, Rec::dir(1).name(16, 1, "B", 3)),
            (18, file(16, "lost.txt")),
            // A folder that is its own parent.
            (19, Rec::dir(1).name(19, 1, "Self", 3)),
            // A folder with two names (not possible on a healthy volume):
            // it appears once.
            (
                20,
                Rec::dir(1).name(5, 5, "Twice", 3).name(21, 1, "Again", 3),
            ),
            (21, Rec::dir(1).name(5, 5, "Other", 3)),
            (22, file(20, "inside.txt")),
            // A file whose parent is a file.
            (23, file(22, "under-a-file.txt")),
            // A file that claims to be the parent of the root.
            (24, file(5, "ok.txt")),
            // Parent beyond the end of the MFT.
            (25, file(4000, "far.txt")),
            // The same name twice in one folder: a hard link to itself.
            (
                26,
                Rec::file(1)
                    .name(5, 5, "dup.txt", 1)
                    .name(5, 5, "dup.txt", 1)
                    .data_resident("", 7),
            ),
        ]);
        let out = run(layout.image(&records), 512, 2, 4096).unwrap();
        let mut p: Vec<String> = paths(&out)
            .into_iter()
            .filter(|x| !x.contains('$') && x != "X:\\")
            .collect();
        p.sort();
        assert_eq!(
            p,
            vec![
                "X:\\Other",
                "X:\\Twice",
                "X:\\Twice\\inside.txt",
                "X:\\dup.txt",
                "X:\\dup.txt",
                "X:\\ok.txt",
            ]
        );
        // A, B, lost.txt, Self, under-a-file.txt (far.txt has no valid name).
        assert_eq!(out.dropped, 5);
        let t = &out.tree;
        let root = t.roots()[0];
        // 4 metafiles + inside + ok + dup (once).
        assert_eq!(t.node(root).files, 4 + 3);
        let dups: Vec<u64> = (1..t.len() as u32)
            .filter(|&i| t.name(i) == "dup.txt")
            .map(|i| t.node(i).size)
            .collect();
        assert_eq!(dups.iter().sum::<u64>(), 7);
    }

    #[test]
    fn extension_records_can_carry_names() {
        // A file with many hard links: the further names are in an
        // extension record.
        let layout = Layout::standard();
        let mut records: Vec<(u32, Rec)> =
            sample_records().into_iter().filter(|r| r.0 < 17).collect();
        records.extend([
            (
                17,
                Rec::file(6)
                    .std_info(UNIX_2020, 0)
                    .name(5, 5, "first", 1)
                    .data("", 8192, 6000),
            ),
            (
                20,
                Rec::extension_of(17, 6)
                    .name(16, 1, "second", 1)
                    .name(16, 1, "third", 1),
            ),
            // Refers to an earlier life of record 17: ignored.
            (
                21,
                Rec::extension_of(17, 5)
                    .name(16, 1, "ghost", 1)
                    .data("", 4096, 4096),
            ),
        ]);
        let out = run(layout.image(&records), 512, 1, 4096).unwrap();
        let r: Vec<Row> = rows(&out.tree)
            .into_iter()
            .filter(|x| !x.0.contains('$') && x.0 != "X:\\")
            .collect();
        let brief: Vec<(&str, u16, u64, u64)> =
            r.iter().map(|x| (x.0.as_str(), x.1, x.2, x.3)).collect();
        // The first name in the record carries the file.
        assert_eq!(
            brief,
            vec![
                ("X:\\Docs", flags::DIR, 0, 0),
                ("X:\\Docs\\second", flags::HARDLINK, 0, 0),
                ("X:\\Docs\\third", flags::HARDLINK, 0, 0),
                ("X:\\first", 0, 6000, 8192),
            ]
        );
        assert_eq!(out.dropped, 0);
    }

    #[test]
    fn cancel_stops_the_scan() {
        let layout = Layout::standard();
        let image = layout.image(&sample_records());
        for threads in [1, 4] {
            let progress = Progress::default();
            progress.cancel.store(true, Ordering::Relaxed);
            let mut vol = MemVolume::new(image.clone(), 512);
            let err = scan_with(&mut vol, "X:\\", threads, 4096, &progress)
                .err()
                .unwrap();
            assert_eq!(err, CANCELLED);
        }
    }

    /// xorshift64*: deterministic, good enough to pick bytes to damage.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 >> 12;
            self.0 ^= self.0 << 25;
            self.0 ^= self.0 >> 27;
            self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    #[test]
    fn random_damage_never_panics_or_hangs() {
        let layout = Layout::standard();
        let good = layout.image(&sample_records());
        let mut records = layout.mft_records();
        records.extend(sample_records());
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let interesting = [0u8, 1, 2, 8, 0x10, 0x18, 0x30, 0x7F, 0x80, 0xFE, 0xFF];
        let (mut ok, mut failed) = (0, 0);
        // Part 1: damage inside the records, with the protection re-applied,
        // so that the damage reaches the attribute parser.
        for round in 0..6000 {
            let mut image = good.clone();
            let hits = 1 + rng.below(4);
            for _ in 0..hits {
                let number = if round % 5 == 0 { 0 } else { rng.below(36) };
                let Some(rec) = records.iter().find(|r| r.0 as usize == number) else {
                    continue;
                };
                let mut bytes = rec.1.build(1024, number as u32);
                unprotect(&mut bytes);
                for _ in 0..1 + rng.below(6) {
                    // Mostly in the used part, where it matters.
                    let span = if rng.below(4) == 0 { 1024 } else { 0x1C0 };
                    let pos = rng.below(span);
                    bytes[pos] = match rng.below(3) {
                        0 => interesting[rng.below(interesting.len())],
                        1 => bytes[pos] ^ (1 << rng.below(8)),
                        _ => rng.next() as u8,
                    };
                }
                if &bytes[0..4] == b"FILE"
                    && bytes[4] == 0x30
                    && bytes[5] == 0
                    && bytes[6] == 3
                    && bytes[7] == 0
                {
                    protect(&mut bytes, 0x1234);
                }
                layout.write_virtual(&mut image, number * 1024, &bytes);
            }
            // Mostly on one thread: starting threads thousands of times is
            // what would make this test slow.
            let threads = if round % 16 == 0 { 3 } else { 1 };
            match run(image, 512, threads, 4096) {
                Ok(out) => {
                    ok += 1;
                    // Whatever came out is a well-formed tree.
                    let t = &out.tree;
                    assert_eq!(t.roots().len(), 1);
                    assert!(t.len() <= 40);
                }
                Err(_) => failed += 1,
            }
        }
        // Part 2: raw damage anywhere in the image, boot sector included.
        for round in 0..3000 {
            let mut image = good.clone();
            for _ in 0..1 + rng.below(8) {
                let pos = match rng.below(4) {
                    0 => rng.below(0x60),                 // boot sector fields
                    1 => 4 * 4096 + rng.below(0x200),     // MFT record 0
                    2 => 4 * 4096 + rng.below(16 * 1024), // first fragment
                    _ => rng.below(image.len()),
                };
                image[pos] = if rng.below(2) == 0 {
                    interesting[rng.below(interesting.len())]
                } else {
                    rng.next() as u8
                };
            }
            match run(image, 512, 1 + (round % 16 == 0) as usize, 4096) {
                Ok(_) => ok += 1,
                Err(_) => failed += 1,
            }
        }
        // Both outcomes occur: the damage is neither always fatal nor
        // always harmless.
        assert!(ok > 500, "{ok} scans survived");
        assert!(failed > 100, "{failed} scans failed cleanly");
    }

    #[test]
    fn random_bytes_as_records() {
        // Pure noise with a valid-looking frame around it.
        let geom = parse_boot(&Layout::standard().boot()).unwrap();
        let mut rng = Rng(42);
        let progress = Progress::default();
        for _ in 0..4000 {
            let mut buf = vec![0u8; 4 * 1024];
            for b in buf.iter_mut() {
                *b = rng.next() as u8;
            }
            for r in 0..4 {
                let rec = &mut buf[r * 1024..(r + 1) * 1024];
                rec[0..4].copy_from_slice(b"FILE");
                rec[4..8].copy_from_slice(&[0x30, 0, 3, 0]);
                rec[0x14..0x16].copy_from_slice(&0x38u16.to_le_bytes());
                rec[0x16] |= 1;
                let used = 0x40 + rng.below(0x3C0) as u32;
                rec[0x18..0x1C].copy_from_slice(&used.to_le_bytes());
                if rng.below(2) == 0 {
                    rec[0x20..0x28].fill(0);
                }
                // A plausible first attribute header, random after that.
                let types = [0x10u32, 0x20, 0x30, 0x80, 0xC0, 0xA0];
                rec[0x38..0x3C].copy_from_slice(&types[rng.below(types.len())].to_le_bytes());
                let len = (0x18 + rng.below(0x100) as u32) & !7;
                rec[0x3C..0x40].copy_from_slice(&len.to_le_bytes());
                rec[0x40] = rng.below(2) as u8;
                protect(rec, 0xBEEF);
            }
            let mut out = ChunkOut::default();
            parse_chunk(&mut buf, 16, 4, &geom, &mut out, &progress);
            assert_eq!(out.recs.len(), 4);
            for n in &out.names {
                assert!(n.off as usize + n.len as usize <= out.text.len());
                assert!(std::str::from_utf8(
                    &out.text[n.off as usize..n.off as usize + n.len as usize]
                )
                .is_ok());
            }
            let table = Table::merge(vec![out], 20);
            let _ = table.into_tree("X:\\", &progress);
        }
    }
}
