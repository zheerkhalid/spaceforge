//! Questions asked of a finished scan: what kinds of files, which are the
//! largest, the oldest, how sizes and ages are distributed, and search.
//!
//! Everything here is a pure function of the tree (run on a worker thread)
//! and makes exactly one pass over the nodes below `root`. "Top n" lists use
//! a bounded heap, so they stay fast with millions of nodes.
//!
//! File statistics count real files only: folders and the extra names of
//! hard-linked files (`flags::HARDLINK`) are skipped, so nothing is counted
//! twice.

use crate::filetypes::Category;
use crate::tree::{flags, Node, NodeId, Tree, ROOT};
use crate::util;
use std::cmp::Ordering;

/// Totals for one extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ExtStat {
    /// Interned extension id (see `Tree::ext_name`); 0 = files without one.
    pub ext: u16,
    pub files: u64,
    pub size: u64,
    pub alloc: u64,
}

/// Totals for one category.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CategoryStat {
    pub category: Category,
    pub files: u64,
    pub size: u64,
    pub alloc: u64,
}

/// Totals for one owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct OwnerStat {
    /// Interned owner id (see `Tree::owner_name`); 0 = unknown.
    pub owner: u16,
    pub files: u64,
    pub size: u64,
    pub alloc: u64,
}

/// One bar of a histogram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bucket {
    pub label: &'static str,
    pub files: u64,
    pub size: u64,
    pub alloc: u64,
}

/// Which entries a search or a list should contain. `Default` matches every file.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Filter {
    /// Part of the name, or a pattern with `*` and `?`. Case-insensitive. Empty = any.
    pub text: String,
    /// Only this extension id.
    pub ext: Option<u16>,
    pub category: Option<Category>,
    /// Only this owner id.
    pub owner: Option<u16>,
    /// Inclusive bounds on the size (logical, or on disk when `by_alloc`).
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    /// Only items modified at or before / at or after this Unix time.
    pub modified_before: Option<i64>,
    pub modified_after: Option<i64>,
    /// Match folders instead of files.
    pub folders: bool,
    pub by_alloc: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortBy {
    SizeDesc,
    SizeAsc,
    Oldest,
    Newest,
    Name,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SearchResult {
    /// The best `limit` matches in the requested order.
    pub ids: Vec<NodeId>,
    /// How many items matched in total.
    pub matches: u64,
    /// Their combined logical size and size on disk.
    pub size: u64,
    pub alloc: u64,
}

/// Labels of [`age_buckets`], youngest first.
pub const AGE_LABELS: [&str; 8] = [
    "Last 7 days",
    "Last 30 days",
    "1 - 6 months",
    "6 - 12 months",
    "1 - 2 years",
    "2 - 5 years",
    "Over 5 years",
    "Unknown date",
];

/// Labels of [`size_buckets`], smallest first.
pub const SIZE_LABELS: [&str; 8] = [
    "Empty",
    "Under 16 KB",
    "16 KB - 1 MB",
    "1 - 16 MB",
    "16 - 128 MB",
    "128 MB - 1 GB",
    "1 - 4 GB",
    "Over 4 GB",
];

const DAY: i64 = 86_400;
/// Upper bounds (exclusive, in seconds of age) of the first seven age buckets.
const AGE_LIMITS: [i64; 6] = [
    7 * DAY,
    30 * DAY,
    183 * DAY,
    365 * DAY,
    730 * DAY,
    1826 * DAY,
];

const KB: u64 = 1024;
const MB: u64 = 1024 * KB;
const GB: u64 = 1024 * MB;
/// Lower bounds (inclusive) of the size buckets after "Empty".
const SIZE_FLOORS: [u64; 7] = [1, 16 * KB, MB, 16 * MB, 128 * MB, GB, 4 * GB];

// ------------------------------------------------------------------ helpers

/// Calls `f` for `root` and every live node below it, once each. The whole
/// tree is read as one linear pass over the arena, which is much kinder to
/// the cache than following the child lists.
fn visit(tree: &Tree, root: NodeId, mut f: impl FnMut(NodeId, &Node)) {
    if root == ROOT {
        for (i, n) in tree.nodes().iter().enumerate() {
            if !n.is_dead() {
                f(i as NodeId, n);
            }
        }
    } else {
        tree.walk(root, f);
    }
}

/// A file that takes part in the statistics.
#[inline]
fn counts_as_file(n: &Node) -> bool {
    n.flags & (flags::DIR | flags::HARDLINK) == 0
}

#[inline]
fn measure(n: &Node, by_alloc: bool) -> u64 {
    if by_alloc {
        n.alloc
    } else {
        n.size
    }
}

/// Compares two names the way a case-insensitive file system lists them:
/// by their lower-case form, without allocating.
pub fn cmp_ignore_case(a: &str, b: &str) -> Ordering {
    if a.is_ascii() && b.is_ascii() {
        let (x, y) = (a.as_bytes(), b.as_bytes());
        for i in 0..x.len().min(y.len()) {
            let (p, q) = (x[i].to_ascii_lowercase(), y[i].to_ascii_lowercase());
            if p != q {
                return p.cmp(&q);
            }
        }
        return x.len().cmp(&y.len());
    }
    a.chars()
        .flat_map(char::to_lowercase)
        .cmp(b.chars().flat_map(char::to_lowercase))
}

/// Keeps the best `n` ids seen so far. `rank(a, b) == Less` means that `a`
/// belongs before `b` in the result. The worst kept id sits on top of a
/// binary heap, so a candidate costs one comparison unless it is kept.
struct TopN<F: FnMut(NodeId, NodeId) -> Ordering> {
    heap: Vec<NodeId>,
    n: usize,
    rank: F,
}

impl<F: FnMut(NodeId, NodeId) -> Ordering> TopN<F> {
    fn new(n: usize, rank: F) -> Self {
        TopN {
            heap: Vec::with_capacity(n.min(4096)),
            n,
            rank,
        }
    }

    fn push(&mut self, id: NodeId) {
        if self.n == 0 {
            return;
        }
        if self.heap.len() < self.n {
            self.heap.push(id);
            let mut i = self.heap.len() - 1;
            while i > 0 {
                let parent = (i - 1) / 2;
                if (self.rank)(self.heap[i], self.heap[parent]) == Ordering::Greater {
                    self.heap.swap(i, parent);
                    i = parent;
                } else {
                    break;
                }
            }
        } else if (self.rank)(id, self.heap[0]) == Ordering::Less {
            self.heap[0] = id;
            let len = self.heap.len();
            let mut i = 0;
            loop {
                let (l, r) = (2 * i + 1, 2 * i + 2);
                let mut worst = i;
                if l < len && (self.rank)(self.heap[l], self.heap[worst]) == Ordering::Greater {
                    worst = l;
                }
                if r < len && (self.rank)(self.heap[r], self.heap[worst]) == Ordering::Greater {
                    worst = r;
                }
                if worst == i {
                    break;
                }
                self.heap.swap(i, worst);
                i = worst;
            }
        }
    }

    /// The kept ids, best first.
    fn finish(mut self) -> Vec<NodeId> {
        let mut rank = self.rank;
        self.heap.sort_unstable_by(|&a, &b| rank(a, b));
        self.heap
    }
}

/// Sorts statistics: largest first by `key`, ties by `id`.
fn sort_stats<T>(v: &mut [T], key: impl Fn(&T) -> u64, id: impl Fn(&T) -> u32) {
    v.sort_unstable_by(|a, b| key(b).cmp(&key(a)).then(id(a).cmp(&id(b))));
}

// --------------------------------------------------------------- statistics

/// Per-extension totals below `root`, largest first (by `alloc` if `by_alloc`).
pub fn by_extension(tree: &Tree, root: NodeId, by_alloc: bool) -> Vec<ExtStat> {
    let mut stats = vec![ExtStat::default(); tree.ext_count().max(1)];
    visit(tree, root, |_, n| {
        if counts_as_file(n) {
            if let Some(s) = stats.get_mut(n.ext as usize) {
                s.files += 1;
                s.size += n.size;
                s.alloc += n.alloc;
            }
        }
    });
    let mut out: Vec<ExtStat> = stats
        .into_iter()
        .enumerate()
        .filter(|(_, s)| s.files > 0)
        .map(|(i, s)| ExtStat { ext: i as u16, ..s })
        .collect();
    sort_stats(
        &mut out,
        |s| if by_alloc { s.alloc } else { s.size },
        |s| s.ext as u32,
    );
    out
}

/// Per-category totals below `root`, largest first; empty categories are left out.
pub fn by_category(tree: &Tree, root: NodeId, by_alloc: bool) -> Vec<CategoryStat> {
    let mut stats: Vec<CategoryStat> = Category::ALL
        .iter()
        .map(|&category| CategoryStat {
            category,
            files: 0,
            size: 0,
            alloc: 0,
        })
        .collect();
    // Extension id to category index, looked up once per extension.
    let cats: Vec<u8> = (0..tree.ext_count().max(1))
        .map(|e| tree.ext_category(e as u16).index() as u8)
        .collect();
    visit(tree, root, |_, n| {
        if counts_as_file(n) {
            let c = cats
                .get(n.ext as usize)
                .copied()
                .unwrap_or(Category::Other.index() as u8);
            let s = &mut stats[c as usize];
            s.files += 1;
            s.size += n.size;
            s.alloc += n.alloc;
        }
    });
    stats.retain(|s| s.files > 0);
    sort_stats(
        &mut stats,
        |s| if by_alloc { s.alloc } else { s.size },
        |s| s.category.index() as u32,
    );
    stats
}

/// Per-owner totals below `root`, largest first.
pub fn by_owner(tree: &Tree, root: NodeId, by_alloc: bool) -> Vec<OwnerStat> {
    let mut stats = vec![OwnerStat::default(); tree.owner_count().max(1)];
    visit(tree, root, |_, n| {
        if counts_as_file(n) {
            // An id outside the table cannot be named: count it as unknown.
            let i = if (n.owner as usize) < stats.len() {
                n.owner as usize
            } else {
                0
            };
            let s = &mut stats[i];
            s.files += 1;
            s.size += n.size;
            s.alloc += n.alloc;
        }
    });
    let mut out: Vec<OwnerStat> = stats
        .into_iter()
        .enumerate()
        .filter(|(_, s)| s.files > 0)
        .map(|(i, s)| OwnerStat {
            owner: i as u16,
            ..s
        })
        .collect();
    sort_stats(
        &mut out,
        |s| if by_alloc { s.alloc } else { s.size },
        |s| s.owner as u32,
    );
    out
}

// ---------------------------------------------------------------- top lists

/// The `n` largest files below `root`.
pub fn largest_files(tree: &Tree, root: NodeId, n: usize, by_alloc: bool) -> Vec<NodeId> {
    let nodes = tree.nodes();
    let mut top = TopN::new(n, |a, b| {
        measure(&nodes[b as usize], by_alloc)
            .cmp(&measure(&nodes[a as usize], by_alloc))
            .then(a.cmp(&b))
    });
    visit(tree, root, |id, node| {
        if counts_as_file(node) {
            top.push(id);
        }
    });
    top.finish()
}

/// The `n` largest folders strictly below `root` (scan roots excluded).
pub fn largest_dirs(tree: &Tree, root: NodeId, n: usize, by_alloc: bool) -> Vec<NodeId> {
    let nodes = tree.nodes();
    let mut top = TopN::new(n, |a, b| {
        measure(&nodes[b as usize], by_alloc)
            .cmp(&measure(&nodes[a as usize], by_alloc))
            .then(a.cmp(&b))
    });
    visit(tree, root, |id, node| {
        if node.is_dir() && id != root && id != ROOT && !node.has(flags::ROOT) {
            top.push(id);
        }
    });
    top.finish()
}

/// The `n` files below `root` that were modified longest ago (unknown times are skipped).
pub fn oldest_files(tree: &Tree, root: NodeId, n: usize) -> Vec<NodeId> {
    let nodes = tree.nodes();
    let mut top = TopN::new(n, |a, b| {
        nodes[a as usize]
            .mtime
            .cmp(&nodes[b as usize].mtime)
            .then(a.cmp(&b))
    });
    visit(tree, root, |id, node| {
        if counts_as_file(node) && node.mtime > 0 {
            top.push(id);
        }
    });
    top.finish()
}

/// The `n` most recently modified files below `root`.
pub fn newest_files(tree: &Tree, root: NodeId, n: usize) -> Vec<NodeId> {
    let nodes = tree.nodes();
    let mut top = TopN::new(n, |a, b| {
        nodes[b as usize]
            .mtime
            .cmp(&nodes[a as usize].mtime)
            .then(a.cmp(&b))
    });
    visit(tree, root, |id, node| {
        if counts_as_file(node) && node.mtime > 0 {
            top.push(id);
        }
    });
    top.finish()
}

// --------------------------------------------------------------- histograms

fn empty_buckets(labels: &[&'static str]) -> Vec<Bucket> {
    labels
        .iter()
        .map(|&label| Bucket {
            label,
            files: 0,
            size: 0,
            alloc: 0,
        })
        .collect()
}

/// Index into [`AGE_LABELS`] for a modification time seen from `now`.
pub fn age_bucket_of(mtime: i64, now: i64) -> usize {
    if mtime <= 0 {
        return AGE_LABELS.len() - 1;
    }
    let age = now.saturating_sub(mtime);
    AGE_LIMITS
        .iter()
        .position(|&limit| age < limit)
        .unwrap_or(AGE_LIMITS.len())
}

/// Index into [`SIZE_LABELS`] for a logical size.
pub fn size_bucket_of(size: u64) -> usize {
    SIZE_FLOORS
        .iter()
        .take_while(|&&floor| size >= floor)
        .count()
}

/// Files by age of last modification, seen from `now` (Unix seconds).
/// Fixed buckets, youngest first; always returns every bucket.
pub fn age_buckets(tree: &Tree, root: NodeId, now: i64) -> Vec<Bucket> {
    let mut buckets = empty_buckets(&AGE_LABELS);
    visit(tree, root, |_, n| {
        if counts_as_file(n) {
            let b = &mut buckets[age_bucket_of(n.mtime, now)];
            b.files += 1;
            b.size += n.size;
            b.alloc += n.alloc;
        }
    });
    buckets
}

/// Files by size. Fixed buckets, smallest first; always returns every bucket.
pub fn size_buckets(tree: &Tree, root: NodeId) -> Vec<Bucket> {
    let mut buckets = empty_buckets(&SIZE_LABELS);
    visit(tree, root, |_, n| {
        if counts_as_file(n) {
            let b = &mut buckets[size_bucket_of(n.size)];
            b.files += 1;
            b.size += n.size;
            b.alloc += n.alloc;
        }
    });
    buckets
}

// ------------------------------------------------------------------- search

/// Everything below `root` that passes `filter`: the first `limit` in `sort` order plus totals.
///
/// With `filter.folders` the folders strictly below `root` are searched (never
/// the virtual root or `root` itself); otherwise the files, including the
/// extra names of hard-linked files (their size is 0, so totals stay right).
/// A date filter never matches an item whose date is unknown. `Oldest` lists
/// unknown dates last.
pub fn search(
    tree: &Tree,
    root: NodeId,
    filter: &Filter,
    sort: SortBy,
    limit: usize,
) -> SearchResult {
    let nodes = tree.nodes();
    let pattern = filter.text.to_lowercase();
    let by_alloc = filter.by_alloc;
    let dated = filter.modified_before.is_some() || filter.modified_after.is_some();
    // Category of every extension, so the hot loop does no lookups by name.
    let cat_ok: Option<Vec<bool>> = filter.category.map(|want| {
        (0..tree.ext_count().max(1))
            .map(|e| tree.ext_category(e as u16) == want)
            .collect()
    });

    let rank = |a: NodeId, b: NodeId| -> Ordering {
        let (x, y) = (&nodes[a as usize], &nodes[b as usize]);
        let order = match sort {
            SortBy::SizeDesc => measure(y, by_alloc).cmp(&measure(x, by_alloc)),
            SortBy::SizeAsc => measure(x, by_alloc).cmp(&measure(y, by_alloc)),
            SortBy::Oldest => (x.mtime <= 0)
                .cmp(&(y.mtime <= 0))
                .then(x.mtime.cmp(&y.mtime)),
            SortBy::Newest => y.mtime.cmp(&x.mtime),
            SortBy::Name => cmp_ignore_case(tree.name(a), tree.name(b)),
        };
        order.then(a.cmp(&b))
    };
    let mut top = TopN::new(limit, rank);
    let mut result = SearchResult::default();

    visit(tree, root, |id, n| {
        if n.is_dir() != filter.folders {
            return;
        }
        if n.is_dir() {
            if id == ROOT || id == root || filter.ext.is_some() || filter.category.is_some() {
                return;
            }
        } else {
            if filter.ext.is_some_and(|e| e != n.ext) {
                return;
            }
            if let Some(ok) = &cat_ok {
                if !ok.get(n.ext as usize).copied().unwrap_or(false) {
                    return;
                }
            }
        }
        if filter.owner.is_some_and(|o| o != n.owner) {
            return;
        }
        let m = measure(n, by_alloc);
        if filter.min_size.is_some_and(|min| m < min) || filter.max_size.is_some_and(|max| m > max)
        {
            return;
        }
        if dated
            && (n.mtime <= 0
                || filter.modified_before.is_some_and(|t| n.mtime > t)
                || filter.modified_after.is_some_and(|t| n.mtime < t))
        {
            return;
        }
        if !pattern.is_empty() && !util::wildcard_match(&pattern, tree.name(id)) {
            return;
        }
        result.matches += 1;
        result.size += n.size;
        result.alloc += n.alloc;
        top.push(id);
    });
    result.ids = top.finish();
    result
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    /// Two scan roots, a few folders, one hard link, one removed folder.
    fn sample() -> Tree {
        let mut t = Tree::new();
        let c = t.add_root("C:\\", 0);
        let media = t.add(c, "Media", flags::DIR, 0, 0, 0);
        t.add(media, "holiday.MKV", 0, 5 * GB, 5 * GB, NOW - 3 * DAY);
        t.add(media, "clip.mp4", 0, 200 * MB, 200 * MB, NOW - 20 * DAY);
        t.add(
            media,
            "song.flac",
            0,
            30 * MB,
            30 * MB + 4096,
            NOW - 100 * DAY,
        );
        let docs = t.add(c, "Docs", flags::DIR, 0, 0, 0);
        t.add(docs, "report.pdf", 0, 2 * MB, 2 * MB, NOW - 300 * DAY);
        t.add(docs, "Notes.TXT", 0, 100, 4096, NOW - 500 * DAY);
        t.add(docs, "empty.txt", 0, 0, 0, NOW - 1000 * DAY);
        t.add(docs, "old.txt", 0, 20 * KB, 20 * KB, NOW - 3000 * DAY);
        t.add(docs, "undated", 0, 500, 4096, 0);
        // A second name of holiday.MKV: must not be counted again.
        t.add(
            docs,
            "link.mkv",
            flags::HARDLINK,
            5 * GB,
            5 * GB,
            NOW - 3 * DAY,
        );
        let gone = t.add(c, "Gone", flags::DIR, 0, 0, 0);
        t.add(gone, "deleted.iso", 0, 9 * GB, 9 * GB, NOW);
        let d = t.add_root("D:\\Work", 0);
        let src = t.add(d, "src", flags::DIR, 0, 0, 0);
        t.add(src, "main.rs", 0, 3000, 4096, NOW + 50);
        t.add(src, "big.bin", 0, 600 * MB, 300 * MB, NOW - 40 * DAY);
        let alex = t.intern_owner("PC\\alex");
        let sam = t.intern_owner("PC\\sam");
        t.aggregate();
        t.remove(gone);
        for (i, n) in t.nodes().to_vec().iter().enumerate() {
            if !n.is_dead() && !n.is_dir() {
                let owner = match t.ext_name(n.ext) {
                    "rs" | "bin" => sam,
                    "txt" => 0,
                    _ => alex,
                };
                t.set_owner(i as NodeId, owner);
            }
        }
        t
    }

    fn find(t: &Tree, name: &str) -> NodeId {
        (0..t.len() as NodeId)
            .find(|&i| t.is_live(i) && t.name(i) == name)
            .unwrap_or_else(|| panic!("{name} not in the tree"))
    }

    fn names(t: &Tree, ids: &[NodeId]) -> Vec<String> {
        ids.iter().map(|&i| t.name(i).to_string()).collect()
    }

    #[test]
    fn extensions_are_totalled_and_sorted() {
        let t = sample();
        let stats = by_extension(&t, ROOT, false);
        let list: Vec<(&str, u64, u64)> = stats
            .iter()
            .map(|s| (t.ext_name(s.ext), s.files, s.size))
            .collect();
        assert_eq!(
            list,
            vec![
                ("mkv", 1, 5 * GB),
                ("bin", 1, 600 * MB),
                ("mp4", 1, 200 * MB),
                ("flac", 1, 30 * MB),
                ("pdf", 1, 2 * MB),
                ("txt", 3, 20 * KB + 100),
                ("rs", 1, 3000),
                ("", 1, 500),
            ]
        );
        let total: u64 = stats.iter().map(|s| s.size).sum();
        assert_eq!(total, t.node(ROOT).size);
        let files: u64 = stats.iter().map(|s| s.files).sum();
        assert_eq!(files, t.node(ROOT).files as u64);
        // On disk the sparse-ish "big.bin" falls behind the clip.
        let by_disk = by_extension(&t, ROOT, true);
        assert_eq!(t.ext_name(by_disk[1].ext), "bin");
        assert_eq!(by_disk[1].alloc, 300 * MB);
        assert!(by_disk.windows(2).all(|w| w[0].alloc >= w[1].alloc));
        // A sub-folder only sees its own files.
        let docs = find(&t, "Docs");
        let sub = by_extension(&t, docs, false);
        assert_eq!(sub.len(), 3);
        assert_eq!(t.ext_name(sub[0].ext), "pdf");
        assert_eq!(sub.iter().map(|s| s.files).sum::<u64>(), 5);
        // A single file as root, and an empty tree.
        let one = by_extension(&t, find(&t, "clip.mp4"), false);
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].size, 200 * MB);
        assert!(by_extension(&Tree::new(), ROOT, false).is_empty());
        // A removed node as root yields nothing.
        assert!(by_extension(&t, find_dead(&t), false).is_empty());
    }

    fn find_dead(t: &Tree) -> NodeId {
        (0..t.len() as NodeId).find(|&i| !t.is_live(i)).unwrap()
    }

    #[test]
    fn equal_sizes_are_ordered_by_id() {
        let mut t = Tree::new();
        let r = t.add_root("C:\\", 0);
        for name in ["a.zzz", "b.yyy", "c.xxx"] {
            t.add(r, name, 0, 10, 10, 1);
        }
        t.aggregate();
        let stats = by_extension(&t, ROOT, false);
        let exts: Vec<u16> = stats.iter().map(|s| s.ext).collect();
        assert_eq!(exts, vec![1, 2, 3]);
        let files = largest_files(&t, ROOT, 2, false);
        assert_eq!(names(&t, &files), ["a.zzz", "b.yyy"]);
    }

    #[test]
    fn categories_and_owners() {
        let t = sample();
        let cats = by_category(&t, ROOT, false);
        let list: Vec<(Category, u64, u64)> =
            cats.iter().map(|c| (c.category, c.files, c.size)).collect();
        assert_eq!(
            list,
            vec![
                (Category::Video, 2, 5 * GB + 200 * MB),
                (Category::System, 1, 600 * MB),
                (Category::Audio, 1, 30 * MB),
                (Category::Document, 4, 2 * MB + 20 * KB + 100),
                (Category::Code, 1, 3000),
                (Category::Other, 1, 500),
            ]
        );
        let owners = by_owner(&t, ROOT, false);
        let list: Vec<(&str, u64, u64)> = owners
            .iter()
            .map(|o| (t.owner_name(o.owner), o.files, o.size))
            .collect();
        assert_eq!(
            list,
            vec![
                ("PC\\alex", 5, 5 * GB + 232 * MB + 500),
                ("PC\\sam", 2, 600 * MB + 3000),
                ("", 3, 20 * KB + 100),
            ]
        );
        // Without owner information everything is "unknown".
        let mut plain = Tree::new();
        let r = plain.add_root("C:\\", 0);
        plain.add(r, "x", 0, 7, 7, 0);
        plain.aggregate();
        assert_eq!(
            by_owner(&plain, ROOT, false),
            vec![OwnerStat {
                owner: 0,
                files: 1,
                size: 7,
                alloc: 7
            }]
        );
    }

    #[test]
    fn top_lists() {
        let t = sample();
        let big = largest_files(&t, ROOT, 3, false);
        assert_eq!(names(&t, &big), ["holiday.MKV", "big.bin", "clip.mp4"]);
        let big = largest_files(&t, ROOT, 3, true);
        assert_eq!(names(&t, &big), ["holiday.MKV", "big.bin", "clip.mp4"]);
        let big = largest_files(&t, ROOT, 2, true);
        assert_eq!(names(&t, &big), ["holiday.MKV", "big.bin"]);
        // More asked for than there are: everything, still sorted, no hard link, no dead file.
        let all = largest_files(&t, ROOT, 1000, false);
        assert_eq!(all.len(), 10);
        assert!(all
            .windows(2)
            .all(|w| t.node(w[0]).size >= t.node(w[1]).size));
        assert!(!names(&t, &all).contains(&"link.mkv".to_string()));
        assert!(!names(&t, &all).contains(&"deleted.iso".to_string()));
        assert!(largest_files(&t, ROOT, 0, false).is_empty());

        let dirs = largest_dirs(&t, ROOT, 10, false);
        assert_eq!(names(&t, &dirs), ["Media", "src", "Docs"]);
        let dirs = largest_dirs(&t, ROOT, 1, true);
        assert_eq!(names(&t, &dirs), ["Media"]);
        // Strictly below the given folder.
        let c = t.roots()[0];
        assert_eq!(
            names(&t, &largest_dirs(&t, c, 10, false)),
            ["Media", "Docs"]
        );
        assert!(largest_dirs(&t, find(&t, "Media"), 10, false).is_empty());

        let old = oldest_files(&t, ROOT, 3);
        assert_eq!(names(&t, &old), ["old.txt", "empty.txt", "Notes.TXT"]);
        // The undated file is never "oldest".
        let all_old = oldest_files(&t, ROOT, 100);
        assert_eq!(all_old.len(), 9);
        assert!(!names(&t, &all_old).contains(&"undated".to_string()));
        let new = newest_files(&t, ROOT, 3);
        assert_eq!(names(&t, &new), ["main.rs", "holiday.MKV", "clip.mp4"]);
    }

    #[test]
    fn parent_and_child_folders_may_both_be_listed() {
        let mut t = Tree::new();
        let r = t.add_root("C:\\", 0);
        let a = t.add(r, "Outer", flags::DIR, 0, 0, 0);
        let b = t.add(a, "Inner", flags::DIR, 0, 0, 0);
        t.add(b, "f.bin", 0, 100, 100, 1);
        t.add(r, "Small", flags::DIR, 0, 0, 0);
        t.aggregate();
        let dirs = largest_dirs(&t, ROOT, 2, false);
        assert_eq!(names(&t, &dirs), ["Outer", "Inner"]);
    }

    #[test]
    fn age_histogram() {
        let t = sample();
        let b = age_buckets(&t, ROOT, NOW);
        let labels: Vec<&str> = b.iter().map(|x| x.label).collect();
        assert_eq!(labels, AGE_LABELS);
        let files: Vec<u64> = b.iter().map(|x| x.files).collect();
        // 7d: holiday + main.rs (in the future); 30d: clip; 1-6 months: song, big.bin;
        // 6-12 months: report; 1-2 years: Notes; 2-5 years: empty; over 5: old; unknown: undated.
        assert_eq!(files, vec![2, 1, 2, 1, 1, 1, 1, 1]);
        assert_eq!(b[0].size, 5 * GB + 3000);
        assert_eq!(b[7].size, 500);
        assert_eq!(
            b.iter().map(|x| x.size).sum::<u64>(),
            t.node(ROOT).size,
            "every file is in exactly one bucket"
        );
        assert_eq!(b.iter().map(|x| x.alloc).sum::<u64>(), t.node(ROOT).alloc);
        // An empty tree still has every bucket.
        let e = age_buckets(&Tree::new(), ROOT, NOW);
        assert_eq!(e.len(), 8);
        assert!(e.iter().all(|x| x.files == 0));
        // Bucket edges.
        assert_eq!(age_bucket_of(NOW - 7 * DAY + 1, NOW), 0);
        assert_eq!(age_bucket_of(NOW - 7 * DAY, NOW), 1);
        assert_eq!(age_bucket_of(NOW - 30 * DAY, NOW), 2);
        assert_eq!(age_bucket_of(NOW - 365 * DAY, NOW), 4);
        assert_eq!(age_bucket_of(NOW - 1826 * DAY, NOW), 6);
        assert_eq!(age_bucket_of(1, NOW), 6);
        assert_eq!(age_bucket_of(0, NOW), 7);
        assert_eq!(age_bucket_of(-5, NOW), 7);
        assert_eq!(age_bucket_of(i64::MAX, NOW), 0);
        assert_eq!(age_bucket_of(1, i64::MAX), 6);
    }

    #[test]
    fn size_histogram() {
        let t = sample();
        let b = size_buckets(&t, ROOT);
        let labels: Vec<&str> = b.iter().map(|x| x.label).collect();
        assert_eq!(labels, SIZE_LABELS);
        let files: Vec<u64> = b.iter().map(|x| x.files).collect();
        // empty.txt | Notes, undated, main.rs | old.txt | report | song | clip, big.bin | - | holiday
        assert_eq!(files, vec![1, 3, 1, 1, 1, 2, 0, 1]);
        assert_eq!(b.iter().map(|x| x.size).sum::<u64>(), t.node(ROOT).size);
        assert_eq!(size_bucket_of(0), 0);
        assert_eq!(size_bucket_of(1), 1);
        assert_eq!(size_bucket_of(16 * KB - 1), 1);
        assert_eq!(size_bucket_of(16 * KB), 2);
        assert_eq!(size_bucket_of(MB), 3);
        assert_eq!(size_bucket_of(16 * MB), 4);
        assert_eq!(size_bucket_of(128 * MB), 5);
        assert_eq!(size_bucket_of(GB), 6);
        assert_eq!(size_bucket_of(4 * GB - 1), 6);
        assert_eq!(size_bucket_of(4 * GB), 7);
        assert_eq!(size_bucket_of(u64::MAX), 7);
        assert_eq!(size_buckets(&Tree::new(), ROOT).len(), 8);
    }

    #[test]
    fn search_filters() {
        let t = sample();
        let all = search(&t, ROOT, &Filter::default(), SortBy::SizeDesc, 100);
        // Ten files plus the hard link name.
        assert_eq!(all.matches, 11);
        assert_eq!(all.size, t.node(ROOT).size);
        assert_eq!(all.alloc, t.node(ROOT).alloc);
        assert_eq!(t.name(all.ids[0]), "holiday.MKV");

        let f = |filter: Filter, sort: SortBy| {
            let r = search(&t, ROOT, &filter, sort, 100);
            assert_eq!(r.matches as usize, r.ids.len());
            names(&t, &r.ids)
        };
        // Plain text is "contains", case-insensitive.
        let text = |s: &str| Filter {
            text: s.into(),
            ..Default::default()
        };
        assert_eq!(f(text("NOTES"), SortBy::Name), ["Notes.TXT"]);
        assert_eq!(
            f(text("*.txt"), SortBy::Name),
            ["empty.txt", "Notes.TXT", "old.txt"]
        );
        assert_eq!(f(text("?ld.*"), SortBy::Name), ["old.txt"]);
        assert!(f(text("nothing like this"), SortBy::Name).is_empty());
        // Extension and category.
        let ext = Filter {
            ext: t.ext_id("mkv"),
            ..Default::default()
        };
        assert_eq!(f(ext, SortBy::SizeDesc), ["holiday.MKV", "link.mkv"]);
        let no_ext = Filter {
            ext: Some(0),
            ..Default::default()
        };
        assert_eq!(f(no_ext, SortBy::Name), ["undated"]);
        let cat = Filter {
            category: Some(Category::Document),
            ..Default::default()
        };
        assert_eq!(
            f(cat, SortBy::SizeAsc),
            ["empty.txt", "Notes.TXT", "old.txt", "report.pdf"]
        );
        // Owner.
        let owner = Filter {
            owner: Some(2),
            ..Default::default()
        };
        assert_eq!(f(owner, SortBy::SizeDesc), ["big.bin", "main.rs"]);
        // Size bounds are inclusive, logical or on disk.
        let sized = Filter {
            min_size: Some(2 * MB),
            max_size: Some(200 * MB),
            ..Default::default()
        };
        assert_eq!(
            f(sized, SortBy::SizeDesc),
            ["clip.mp4", "song.flac", "report.pdf"]
        );
        let on_disk = Filter {
            min_size: Some(300 * MB),
            max_size: Some(300 * MB),
            by_alloc: true,
            ..Default::default()
        };
        assert_eq!(f(on_disk, SortBy::SizeDesc), ["big.bin"]);
        // Dates: inclusive, and unknown dates never match.
        let before = Filter {
            modified_before: Some(NOW - 500 * DAY),
            ..Default::default()
        };
        assert_eq!(
            f(before, SortBy::Oldest),
            ["old.txt", "empty.txt", "Notes.TXT"]
        );
        let after = Filter {
            modified_after: Some(NOW - 3 * DAY),
            ..Default::default()
        };
        assert_eq!(
            f(after, SortBy::Newest),
            ["main.rs", "holiday.MKV", "link.mkv"]
        );
        let window = Filter {
            modified_after: Some(NOW - 100 * DAY),
            modified_before: Some(NOW - 20 * DAY),
            ..Default::default()
        };
        assert_eq!(
            f(window, SortBy::Newest),
            ["clip.mp4", "big.bin", "song.flac"]
        );
        // Combined.
        let combined = Filter {
            text: "o".into(),
            category: Some(Category::Document),
            min_size: Some(1),
            ..Default::default()
        };
        assert_eq!(
            f(combined, SortBy::Name),
            ["Notes.TXT", "old.txt", "report.pdf"]
        );
    }

    #[test]
    fn search_orders_limits_and_scopes() {
        let t = sample();
        // The limit cuts the list but not the totals.
        let r = search(&t, ROOT, &Filter::default(), SortBy::SizeDesc, 2);
        assert_eq!(names(&t, &r.ids), ["holiday.MKV", "big.bin"]);
        assert_eq!(r.matches, 11);
        assert_eq!(r.size, t.node(ROOT).size);
        let r = search(&t, ROOT, &Filter::default(), SortBy::SizeAsc, 3);
        assert_eq!(names(&t, &r.ids), ["empty.txt", "link.mkv", "Notes.TXT"]);
        let r = search(&t, ROOT, &Filter::default(), SortBy::Name, 4);
        assert_eq!(
            names(&t, &r.ids),
            ["big.bin", "clip.mp4", "empty.txt", "holiday.MKV"]
        );
        // "Oldest" puts unknown dates last.
        let r = search(&t, ROOT, &Filter::default(), SortBy::Oldest, 100);
        assert_eq!(t.name(r.ids[0]), "old.txt");
        assert_eq!(t.name(*r.ids.last().unwrap()), "undated");
        let r = search(&t, ROOT, &Filter::default(), SortBy::Newest, 100);
        assert_eq!(t.name(r.ids[0]), "main.rs");
        assert_eq!(t.name(*r.ids.last().unwrap()), "undated");
        let r = search(&t, ROOT, &Filter::default(), SortBy::Name, 0);
        assert!(r.ids.is_empty());
        assert_eq!(r.matches, 11);
        // Below one folder only.
        let media = find(&t, "Media");
        let r = search(&t, media, &Filter::default(), SortBy::Name, 100);
        assert_eq!(names(&t, &r.ids), ["clip.mp4", "holiday.MKV", "song.flac"]);
        assert_eq!(r.size, t.node(media).size);
        // Folders: never the virtual root, the search root or removed folders.
        let folders = Filter {
            folders: true,
            ..Default::default()
        };
        let r = search(&t, ROOT, &folders, SortBy::SizeDesc, 100);
        assert_eq!(
            names(&t, &r.ids),
            ["C:\\", "Media", "D:\\Work", "src", "Docs"]
        );
        let r = search(&t, t.roots()[0], &folders, SortBy::Name, 100);
        assert_eq!(names(&t, &r.ids), ["Docs", "Media"]);
        let named = Filter {
            folders: true,
            text: "DOC".into(),
            ..Default::default()
        };
        let r = search(&t, ROOT, &named, SortBy::Name, 100);
        assert_eq!(names(&t, &r.ids), ["Docs"]);
        assert_eq!(r.size, t.node(find(&t, "Docs")).size);
        // Type filters make no sense for folders.
        let typed = Filter {
            folders: true,
            category: Some(Category::Other),
            ..Default::default()
        };
        assert_eq!(search(&t, ROOT, &typed, SortBy::Name, 100).matches, 0);
        let typed = Filter {
            folders: true,
            ext: Some(0),
            ..Default::default()
        };
        assert_eq!(search(&t, ROOT, &typed, SortBy::Name, 100).matches, 0);
    }

    #[test]
    fn names_compare_without_case() {
        assert_eq!(cmp_ignore_case("abc", "ABD"), Ordering::Less);
        assert_eq!(cmp_ignore_case("ABC", "abc"), Ordering::Equal);
        assert_eq!(cmp_ignore_case("ab", "ABC"), Ordering::Less);
        assert_eq!(cmp_ignore_case("b", "A"), Ordering::Greater);
        assert_eq!(cmp_ignore_case("ÄRGER", "ärger"), Ordering::Equal);
        assert_eq!(cmp_ignore_case("Zebra", "ärger"), Ordering::Less);
        assert_eq!(cmp_ignore_case("", ""), Ordering::Equal);
    }

    #[test]
    fn top_n_matches_a_full_sort() {
        // Pseudo-random values with many ties, checked against sorting everything.
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let values: Vec<u64> = (0..5000)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state % 700
            })
            .collect();
        for n in [0usize, 1, 2, 7, 100, 4999, 5000, 9000] {
            let mut top = TopN::new(n, |a, b| {
                values[b as usize].cmp(&values[a as usize]).then(a.cmp(&b))
            });
            for id in 0..values.len() as NodeId {
                top.push(id);
            }
            let got = top.finish();
            let mut want: Vec<NodeId> = (0..values.len() as NodeId).collect();
            want.sort_by(|&a, &b| values[b as usize].cmp(&values[a as usize]).then(a.cmp(&b)));
            want.truncate(n);
            assert_eq!(got, want, "n = {n}");
        }
    }

    /// 1,000,000 files in 2,000 folders, built without touching the disk.
    pub(crate) fn big_tree() -> Tree {
        const EXTS: [&str; 16] = [
            "txt", "jpg", "mkv", "rs", "dll", "log", "zip", "pdf", "png", "mp3", "json", "exe",
            "db", "iso", "ttf", "",
        ];
        let mut t = Tree::with_capacity(1_002_100);
        let root = t.add_root("X:\\", 0);
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut name = String::new();
        let mut group = root;
        let mut dir = root;
        for i in 0..1_000_000u32 {
            if i % 50_000 == 0 {
                group = t.add(
                    root,
                    &format!("Group {:02}", i / 50_000),
                    flags::DIR,
                    0,
                    0,
                    0,
                );
            }
            if i % 500 == 0 {
                dir = t.add(
                    group,
                    &format!("Folder {:04}", i / 500),
                    flags::DIR,
                    0,
                    0,
                    0,
                );
            }
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            let ext = EXTS[(state % 16) as usize];
            name.clear();
            use std::fmt::Write;
            let _ = write!(name, "item_{i:07}");
            if !ext.is_empty() {
                name.push('.');
                name.push_str(ext);
            }
            let size = (state >> 20) % 50_000_000;
            let mtime = 1_500_000_000 + (state >> 40) as i64 % 300_000_000;
            t.add(dir, &name, 0, size, size.div_ceil(4096) * 4096, mtime);
        }
        t.aggregate();
        t
    }

    #[test]
    fn a_million_files_are_analysed_quickly() {
        use std::time::Instant;
        let start = Instant::now();
        let t = big_tree();
        println!("analysis 1M: build tree       {:?}", start.elapsed());
        assert_eq!(t.node(ROOT).files, 1_000_000);
        let limit = std::time::Duration::from_secs(3);

        let start = Instant::now();
        let exts = by_extension(&t, ROOT, false);
        let took = start.elapsed();
        println!("analysis 1M: by_extension     {took:?}");
        assert_eq!(exts.len(), 16);
        assert_eq!(exts.iter().map(|e| e.files).sum::<u64>(), 1_000_000);
        assert_eq!(exts.iter().map(|e| e.size).sum::<u64>(), t.node(ROOT).size);
        assert!(took < limit, "by_extension took {took:?}");

        let start = Instant::now();
        let big = largest_files(&t, ROOT, 200, false);
        let took = start.elapsed();
        println!("analysis 1M: largest_files    {took:?}");
        assert_eq!(big.len(), 200);
        assert!(big
            .windows(2)
            .all(|w| t.node(w[0]).size >= t.node(w[1]).size));
        let floor = t.node(big[199]).size;
        let larger = t
            .nodes()
            .iter()
            .filter(|n| !n.is_dir() && n.size > floor)
            .count();
        assert!(larger < 200);
        assert!(took < limit, "largest_files took {took:?}");

        let start = Instant::now();
        let filter = Filter {
            text: "item_00012".into(),
            ..Default::default()
        };
        let found = search(&t, ROOT, &filter, SortBy::Name, 200);
        let took = start.elapsed();
        println!("analysis 1M: search (text)    {took:?}");
        assert_eq!(found.matches, 100);
        assert!(t.name(found.ids[0]).starts_with("item_0001200"));
        assert!(took < limit, "text search took {took:?}");

        let start = Instant::now();
        let filter = Filter {
            text: "*_0?5*.MKV".into(),
            ..Default::default()
        };
        let found = search(&t, ROOT, &filter, SortBy::SizeDesc, 200);
        let took = start.elapsed();
        println!("analysis 1M: search (wildcard) {took:?}");
        assert!(found.matches > 0 && found.ids.len() == 200);
        assert!(took < limit * 2, "wildcard search took {took:?}");

        // The same questions below one folder (walks the child lists).
        let group = t.children(t.roots()[0]).next().unwrap();
        let start = Instant::now();
        let exts = by_extension(&t, group, false);
        let dirs = largest_dirs(&t, t.roots()[0], 50, false);
        let ages = age_buckets(&t, ROOT, 1_800_000_000);
        let sizes = size_buckets(&t, ROOT);
        let cats = by_category(&t, ROOT, true);
        let took = start.elapsed();
        println!("analysis 1M: five more passes {took:?}");
        assert_eq!(exts.iter().map(|e| e.files).sum::<u64>(), 50_000);
        assert_eq!(dirs.len(), 50);
        assert_eq!(ages.iter().map(|b| b.files).sum::<u64>(), 1_000_000);
        assert_eq!(sizes.iter().map(|b| b.files).sum::<u64>(), 1_000_000);
        assert_eq!(cats.iter().map(|c| c.files).sum::<u64>(), 1_000_000);
        assert!(took < limit * 3);
    }
}
