//! Treemap layout (squarified), independent of any drawing code.
//!
//! [`squarify`] is the plain algorithm on a list of weights; [`layout`] applies
//! it level by level to a scan tree and returns a flat list of tiles, parents
//! before children. Only what can be seen is subdivided, so the cost depends
//! on the size of the picture and not on the size of the tree.
//!
//! Coordinates are pixels. [`layout`] snaps every tile to whole pixels (the
//! widget lays out in physical pixels), so edges stay crisp and neighbours
//! share their edges exactly.

use crate::tree::{NodeId, Tree};

/// A rectangle in pixels.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        RectF { x, y, w, h }
    }
    pub fn area(&self) -> f32 {
        self.w.max(0.0) * self.h.max(0.0)
    }
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }
    /// Right edge.
    pub fn right(&self) -> f32 {
        self.x + self.w
    }
    /// Bottom edge.
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
}

/// Pseudo node id of the "free space" tile.
pub const FREE_SPACE: NodeId = u32::MAX - 1;

/// One rectangle of the finished layout.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tile {
    /// The node, or [`FREE_SPACE`].
    pub node: NodeId,
    pub rect: RectF,
    /// 0 for the children of the layout root, 1 for their children, ...
    pub depth: u16,
    /// A folder frame that contains further tiles (drawn as a border and
    /// header) as opposed to a leaf (a file, or a folder too small to open).
    pub is_container: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct LayoutOptions {
    /// Weigh by size on disk instead of logical size.
    pub by_alloc: bool,
    /// Rectangles with a shorter side than this (pixels) are not subdivided
    /// further, and items that would be smaller are left out.
    pub min_side: f32,
    /// Upper bound on the number of tiles produced.
    pub max_tiles: usize,
    /// Gap inside a folder frame, in pixels.
    pub padding: f32,
    /// Height of a folder's header strip; frames too small for it get none.
    pub header: f32,
    /// Free bytes to show as an extra top-level tile; 0 = none.
    pub free_space: u64,
}

impl Default for LayoutOptions {
    fn default() -> Self {
        LayoutOptions {
            by_alloc: false,
            min_side: 3.0,
            max_tiles: 30_000,
            padding: 2.0,
            header: 16.0,
            free_space: 0,
        }
    }
}

/// Rectangle edges in double precision: `[x0, y0, x1, y1]`. Neighbours get
/// bit-identical shared edges, which keeps the tiling exact after rounding.
type Edges = [f64; 4];

fn squarify_edges(weights: &[f64], x: f64, y: f64, w: f64, h: f64, out: &mut Vec<Edges>) {
    out.clear();
    out.resize(weights.len(), [x, y, x, y]);
    let usable = |v: f64| v.is_finite() && v > 0.0;
    if !(w > 0.0 && h > 0.0) || !w.is_finite() || !h.is_finite() {
        return;
    }
    let total: f64 = weights.iter().copied().filter(|&v| usable(v)).sum();
    if !usable(total) {
        return;
    }
    let scale = w * h / total;
    let n = weights.len();
    // The free part of the rectangle.
    let (mut fx, mut fy) = (x, y);
    let (x1, y1) = (x + w, y + h);
    let mut remaining = total;
    let mut i = 0;
    loop {
        while i < n && !usable(weights[i]) {
            i += 1;
        }
        if i >= n {
            break;
        }
        let (fw, fh) = (x1 - fx, y1 - fy);
        let short = fw.min(fh);
        let s2 = short * short;
        // Grow the row while the worst aspect ratio in it does not get worse.
        let first = weights[i] * scale;
        let (mut sum, mut lo, mut hi) = (first, first, first);
        let worst_of =
            |sum: f64, lo: f64, hi: f64| (s2 * hi / (sum * sum)).max(sum * sum / (s2 * lo));
        let mut worst = worst_of(sum, lo, hi);
        let mut end = i + 1;
        let mut j = i + 1;
        while j < n {
            if !usable(weights[j]) {
                j += 1;
                continue;
            }
            let a = weights[j] * scale;
            let (sum2, lo2, hi2) = (sum + a, lo.min(a), hi.max(a));
            let worst2 = worst_of(sum2, lo2, hi2);
            if worst2 > worst {
                break;
            }
            sum = sum2;
            lo = lo2;
            hi = hi2;
            worst = worst2;
            j += 1;
            end = j;
        }
        let row_weight: f64 = weights[i..end].iter().copied().filter(|&v| usable(v)).sum();
        remaining -= row_weight;
        // Nothing usable after this row: it takes all that is left.
        let last_row = !weights[end..].iter().any(|&v| usable(v)) || remaining <= 0.0;
        let horizontal_strip = fw < fh; // the row runs along the top edge
        let thickness = if short > 0.0 { sum / short } else { 0.0 };
        if horizontal_strip {
            let bottom = if last_row {
                y1
            } else {
                (fy + thickness).min(y1)
            };
            let mut cx = fx;
            let mut last = usize::MAX;
            for (k, &wk) in weights.iter().enumerate().take(end).skip(i) {
                if !usable(wk) {
                    out[k] = [cx, fy, cx, fy];
                    continue;
                }
                let nx = (cx + wk * scale / sum * fw).min(x1);
                out[k] = [cx, fy, nx, bottom];
                cx = nx;
                last = k;
            }
            if last != usize::MAX {
                out[last][2] = x1;
            }
            fy = bottom;
        } else {
            let right = if last_row {
                x1
            } else {
                (fx + thickness).min(x1)
            };
            let mut cy = fy;
            let mut last = usize::MAX;
            for (k, &wk) in weights.iter().enumerate().take(end).skip(i) {
                if !usable(wk) {
                    out[k] = [fx, cy, fx, cy];
                    continue;
                }
                let ny = (cy + wk * scale / sum * fh).min(y1);
                out[k] = [fx, cy, right, ny];
                cy = ny;
                last = k;
            }
            if last != usize::MAX {
                out[last][3] = y1;
            }
            fx = right;
        }
        i = end;
    }
}

/// Squarified layout of `weights` (in the given order; best results when
/// sorted descending) inside `rect`. Returns one rectangle per weight; zero,
/// negative or NaN weights get an empty rectangle.
pub fn squarify(weights: &[f64], rect: RectF) -> Vec<RectF> {
    let mut edges = Vec::new();
    squarify_edges(
        weights,
        rect.x as f64,
        rect.y as f64,
        rect.w as f64,
        rect.h as f64,
        &mut edges,
    );
    edges
        .iter()
        .map(|e| {
            let (x0, y0, x1, y1) = (e[0] as f32, e[1] as f32, e[2] as f32, e[3] as f32);
            RectF::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
        })
        .collect()
}

/// The frame of a folder tile of the given rectangle: `(padding, header)`.
/// Small frames get less padding and no header strip. The widget uses the
/// same function to find the header it has to label.
pub fn frame_insets(rect: RectF, opts: &LayoutOptions) -> (f32, f32) {
    let short = rect.w.min(rect.h);
    let pad = opts.padding.max(0.0);
    let pad = if short < pad * 6.0 {
        (pad * 0.5).floor()
    } else {
        pad
    };
    let header = opts.header.max(0.0);
    let header = if header > 0.0 && rect.w >= header * 3.0 && rect.h >= header * 2.5 + pad * 2.0 {
        header
    } else {
        0.0
    };
    (pad, header)
}

/// The area of a folder tile that its children share.
pub fn content_rect(rect: RectF, opts: &LayoutOptions) -> RectF {
    let (pad, header) = frame_insets(rect, opts);
    RectF::new(
        rect.x + pad,
        rect.y + pad + header,
        (rect.w - pad * 2.0).max(0.0),
        (rect.h - pad * 2.0 - header).max(0.0),
    )
}

fn can_subdivide(rect: RectF, opts: &LayoutOptions) -> bool {
    let inner = content_rect(rect, opts);
    let need = opts.min_side.max(1.0) * 2.0;
    inner.w >= need && inner.h >= need
}

/// Lays out everything below `root` inside `rect`, parents before children
/// (breadth first, so every level is complete before the next one starts).
pub fn layout(tree: &Tree, root: NodeId, rect: RectF, opts: &LayoutOptions) -> Vec<Tile> {
    let mut tiles: Vec<Tile> = Vec::new();
    if !tree.is_live(root)
        || opts.max_tiles == 0
        || !(rect.w > 0.0 && rect.h > 0.0)
        || !rect.w.is_finite()
        || !rect.h.is_finite()
    {
        return tiles;
    }
    let min_side = opts.min_side.max(1.0);
    let min_area = (min_side as f64) * (min_side as f64);
    let weight_of = |id: NodeId| -> f64 {
        let n = tree.node(id);
        (if opts.by_alloc { n.alloc } else { n.size }) as f64
    };

    // Scratch buffers shared by all levels.
    let mut kids: Vec<(f64, NodeId)> = Vec::new();
    let mut weights: Vec<f64> = Vec::new();
    let mut edges: Vec<Edges> = Vec::new();

    // `usize::MAX` stands for the layout root itself, then the index of each
    // container tile in turn. Tiles are appended while we go, so this visits
    // them breadth first without recursion.
    let mut cursor = usize::MAX;
    loop {
        let (parent, area, depth, top) = if cursor == usize::MAX {
            (root, rect, 0u16, true)
        } else {
            if cursor >= tiles.len() {
                break;
            }
            let t = tiles[cursor];
            if !t.is_container {
                cursor += 1;
                continue;
            }
            (
                t.node,
                content_rect(t.rect, opts),
                t.depth.saturating_add(1),
                false,
            )
        };

        // Children that are large enough to be seen, and the total weight.
        kids.clear();
        let mut total = 0.0f64;
        for c in tree.children(parent) {
            let w = weight_of(c);
            if w > 0.0 {
                total += w;
                kids.push((w, c));
            }
        }
        if top && opts.free_space > 0 {
            let w = opts.free_space as f64;
            total += w;
            kids.push((w, FREE_SPACE));
        }
        let mut placed = 0usize;
        if total > 0.0 && area.w > 0.0 && area.h > 0.0 {
            // A tile of less than min_side x min_side cannot have both sides
            // long enough, so it is dropped before sorting. Its share of the
            // area stays empty (one anonymous weight at the end).
            let threshold = min_area * total / (area.w as f64 * area.h as f64);
            kids.retain(|k| k.0 >= threshold);
            kids.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            let budget = opts.max_tiles.saturating_sub(tiles.len());
            if top {
                // The first level always shows its biggest items.
                kids.truncate(budget);
            }
            if !kids.is_empty() && kids.len() <= budget {
                weights.clear();
                weights.extend(kids.iter().map(|k| k.0));
                let shown: f64 = weights.iter().sum();
                let rest = total - shown;
                if rest > total * 1e-12 {
                    weights.push(rest);
                }
                squarify_edges(
                    &weights,
                    area.x as f64,
                    area.y as f64,
                    area.w as f64,
                    area.h as f64,
                    &mut edges,
                );
                for (k, &(_, id)) in kids.iter().enumerate() {
                    let e = edges[k];
                    let (x0, y0) = (e[0].round() as f32, e[1].round() as f32);
                    let (x1, y1) = (e[2].round() as f32, e[3].round() as f32);
                    let r = RectF::new(x0, y0, x1 - x0, y1 - y0);
                    if r.w < min_side || r.h < min_side {
                        continue;
                    }
                    let is_container =
                        id != FREE_SPACE && tree.node(id).is_dir() && can_subdivide(r, opts);
                    tiles.push(Tile {
                        node: id,
                        rect: r,
                        depth,
                        is_container,
                    });
                    placed += 1;
                }
            }
        }
        if cursor == usize::MAX {
            cursor = 0;
        } else {
            if placed == 0 {
                // Nothing inside is visible (or the budget is used up): the
                // folder is shown as one block.
                tiles[cursor].is_container = false;
            }
            cursor += 1;
        }
    }
    tiles
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::{flags, ROOT};

    fn overlap(a: &RectF, b: &RectF) -> f32 {
        let w = a.right().min(b.right()) - a.x.max(b.x);
        let h = a.bottom().min(b.bottom()) - a.y.max(b.y);
        if w > 0.0 && h > 0.0 {
            w * h
        } else {
            0.0
        }
    }

    fn inside(inner: &RectF, outer: &RectF, eps: f32) -> bool {
        inner.x >= outer.x - eps
            && inner.y >= outer.y - eps
            && inner.right() <= outer.right() + eps
            && inner.bottom() <= outer.bottom() + eps
    }

    fn assert_tiling(weights: &[f64], rect: RectF) -> Vec<RectF> {
        let rects = squarify(weights, rect);
        assert_eq!(rects.len(), weights.len());
        let total: f64 = weights
            .iter()
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .sum();
        let mut area = 0.0f64;
        for (i, r) in rects.iter().enumerate() {
            let w = weights[i];
            if !(w.is_finite() && w > 0.0) {
                assert_eq!(r.area(), 0.0, "weight {w} must get an empty rectangle");
                continue;
            }
            assert!(inside(r, &rect, 0.01), "{r:?} outside {rect:?}");
            let expect = w / total * rect.area() as f64;
            assert!(
                (r.area() as f64 - expect).abs() <= expect * 0.002 + 0.05,
                "area {} expected {expect}",
                r.area()
            );
            area += r.area() as f64;
            for (j, o) in rects.iter().enumerate().skip(i + 1) {
                assert!(
                    overlap(r, o) < 0.05,
                    "rects {i} and {j} overlap: {r:?} {o:?}"
                );
            }
        }
        if total > 0.0 && rect.area() > 0.0 {
            assert!((area - rect.area() as f64).abs() <= rect.area() as f64 * 0.001);
        }
        rects
    }

    #[test]
    fn squarify_tiles_exactly_and_proportionally() {
        assert_tiling(
            &[6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0],
            RectF::new(0.0, 0.0, 600.0, 400.0),
        );
        assert_tiling(
            &[500.0, 300.0, 120.0, 40.0, 20.0, 10.0, 5.0, 3.0, 1.0, 1.0],
            RectF::new(13.5, 7.25, 317.0, 911.0),
        );
        // Unsorted input and very uneven weights still tile.
        assert_tiling(
            &[1.0, 900.0, 3.0, 0.5, 77.0, 12.0],
            RectF::new(-50.0, 20.0, 240.0, 160.0),
        );
        let many: Vec<f64> = (1..=400).rev().map(|v| (v * v) as f64).collect();
        assert_tiling(&many, RectF::new(0.0, 0.0, 1200.0, 700.0));
    }

    #[test]
    fn squarify_known_example() {
        // The classic example: 6 6 4 3 2 2 1 in 6 x 4. The first row is the
        // two sixes stacked on the left, each 3 wide and 2 high.
        let r = squarify(
            &[6.0, 6.0, 4.0, 3.0, 2.0, 2.0, 1.0],
            RectF::new(0.0, 0.0, 6.0, 4.0),
        );
        assert!((r[0].w - 3.0).abs() < 1e-4 && (r[0].h - 2.0).abs() < 1e-4);
        assert!((r[1].y - 2.0).abs() < 1e-4 && (r[1].x - 0.0).abs() < 1e-4);
        assert!((r[2].x - 3.0).abs() < 1e-4);
    }

    #[test]
    fn squarify_equal_weights_are_squarish() {
        for n in [2usize, 3, 4, 5, 9, 16, 30, 100] {
            let rects = assert_tiling(&vec![1.0; n], RectF::new(0.0, 0.0, 800.0, 500.0));
            for r in &rects {
                let ratio = (r.w / r.h).max(r.h / r.w);
                assert!(ratio < 3.0, "n={n}: aspect ratio {ratio} of {r:?}");
            }
        }
        // A perfect square number in a square: all squares.
        let rects = squarify(&[1.0; 16], RectF::new(0.0, 0.0, 400.0, 400.0));
        for r in &rects {
            assert!((r.w - 100.0).abs() < 0.01 && (r.h - 100.0).abs() < 0.01);
        }
    }

    #[test]
    fn squarify_degenerate_inputs() {
        assert!(squarify(&[], RectF::new(0.0, 0.0, 100.0, 100.0)).is_empty());
        let zeros = squarify(&[0.0, 0.0], RectF::new(0.0, 0.0, 100.0, 100.0));
        assert!(zeros.iter().all(|r| r.area() == 0.0));
        let empty = squarify(&[1.0, 2.0], RectF::new(5.0, 5.0, 0.0, 100.0));
        assert_eq!(empty.len(), 2);
        assert!(empty.iter().all(|r| r.area() == 0.0));
        let negative = squarify(&[1.0, 2.0], RectF::new(5.0, 5.0, -10.0, 100.0));
        assert!(negative.iter().all(|r| r.area() == 0.0));
        let weird = [
            f64::NAN,
            4.0,
            -3.0,
            0.0,
            1.0,
            f64::INFINITY,
            f64::NEG_INFINITY,
            3.0,
        ];
        let rects = assert_tiling(&weird, RectF::new(0.0, 0.0, 300.0, 200.0));
        assert!(rects[1].area() > rects[7].area() && rects[7].area() > rects[4].area());
        let nan_rect = squarify(&[1.0], RectF::new(0.0, 0.0, f32::NAN, 10.0));
        assert_eq!(nan_rect[0].area(), 0.0);
    }

    #[test]
    fn squarify_single_item_fills_the_rect() {
        let rect = RectF::new(3.0, 4.0, 123.0, 45.0);
        let r = squarify(&[42.0], rect);
        assert_eq!(r, vec![rect]);
        // ... also when zero weights surround it.
        let r = squarify(&[0.0, 42.0, 0.0], rect);
        assert_eq!(r[1], rect);
    }

    // ------------------------------------------------------------ layout

    /// A small disk: three folders and two loose files.
    fn sample() -> (Tree, NodeId) {
        let mut t = Tree::new();
        let c = t.add_root("C:\\", 0);
        let media = t.add(c, "Media", flags::DIR, 0, 0, 0);
        for i in 0..6u64 {
            t.add(
                media,
                &format!("clip{i}.mkv"),
                0,
                (i + 1) * 40_000,
                (i + 1) * 40_960,
                10,
            );
        }
        let docs = t.add(c, "Docs", flags::DIR, 0, 0, 0);
        let deep = t.add(docs, "Reports", flags::DIR, 0, 0, 0);
        for i in 0..8u64 {
            t.add(deep, &format!("r{i}.pdf"), 0, 20_000 + i * 1000, 24_576, 10);
            t.add(docs, &format!("n{i}.txt"), 0, 9_000, 12_288, 10);
        }
        let tiny = t.add(c, "Tiny", flags::DIR, 0, 0, 0);
        t.add(tiny, "a.ini", 0, 3, 4096, 10);
        t.add(c, "swap.sys", 0, 300_000, 100_000, 10);
        t.add(c, "empty.log", 0, 0, 0, 10);
        t.add(c, "link.bin", flags::HARDLINK, 500_000, 500_000, 10);
        t.add(c, "Empty", flags::DIR, 0, 0, 0);
        t.aggregate();
        (t, c)
    }

    /// Structural checks that must hold for every layout.
    fn check(tree: &Tree, root: NodeId, rect: RectF, opts: &LayoutOptions, tiles: &[Tile]) {
        assert!(tiles.len() <= opts.max_tiles);
        let mut index = std::collections::HashMap::new();
        for (i, t) in tiles.iter().enumerate() {
            assert!(
                t.rect.w >= opts.min_side && t.rect.h >= opts.min_side,
                "tile smaller than min_side: {t:?}"
            );
            assert!(inside(&t.rect, &rect, 0.01), "{t:?} outside {rect:?}");
            assert_eq!(t.rect.x, t.rect.x.round());
            assert_eq!(t.rect.right(), t.rect.right().round());
            assert!(index.insert(t.node, i).is_none(), "node listed twice");
            if t.node == FREE_SPACE {
                assert_eq!(t.depth, 0);
                assert!(!t.is_container);
                continue;
            }
            let n = tree.node(t.node);
            assert!(!n.is_dead());
            if t.is_container {
                assert!(n.is_dir());
            }
            let parent = n.parent;
            if parent == root {
                assert_eq!(t.depth, 0);
            } else {
                // The parent was emitted earlier, as a container, and holds us.
                let pi = *index.get(&parent).expect("parent tile comes first");
                assert!(pi < i);
                let p = &tiles[pi];
                assert!(p.is_container);
                assert_eq!(p.depth + 1, t.depth);
                let inner = content_rect(p.rect, opts);
                assert!(inside(&t.rect, &inner, 0.01), "{t:?} not inside {inner:?}");
            }
        }
        // Siblings never overlap. Group by parent to keep this cheap.
        let mut groups: std::collections::HashMap<NodeId, Vec<RectF>> = Default::default();
        for t in tiles {
            let parent = if t.node == FREE_SPACE {
                root
            } else {
                tree.node(t.node).parent
            };
            groups.entry(parent).or_default().push(t.rect);
        }
        for rects in groups.values() {
            if rects.len() > 3000 {
                continue;
            }
            for (i, a) in rects.iter().enumerate() {
                for b in &rects[i + 1..] {
                    assert_eq!(overlap(a, b), 0.0, "siblings overlap: {a:?} {b:?}");
                }
            }
        }
        // Every container has at least one tile inside.
        for t in tiles.iter().filter(|t| t.is_container) {
            assert!(
                tiles
                    .iter()
                    .any(|c| c.node != FREE_SPACE && tree.node(c.node).parent == t.node),
                "empty container {t:?}"
            );
        }
    }

    #[test]
    fn layout_nests_children_inside_their_parents() {
        let (t, c) = sample();
        let rect = RectF::new(0.0, 0.0, 900.0, 600.0);
        let opts = LayoutOptions::default();
        let tiles = layout(&t, c, rect, &opts);
        check(&t, c, rect, &opts, &tiles);
        // Media, Docs and the big file are there; zero-weight entries are not.
        let names: Vec<&str> = tiles.iter().map(|x| t.name(x.node)).collect();
        for want in [
            "Media",
            "Docs",
            "Reports",
            "swap.sys",
            "clip5.mkv",
            "r0.pdf",
        ] {
            assert!(names.contains(&want), "{want} missing in {names:?}");
        }
        for unwanted in ["empty.log", "link.bin", "Empty"] {
            assert!(!names.contains(&unwanted), "{unwanted} must be skipped");
        }
        let media = tiles.iter().find(|x| t.name(x.node) == "Media").unwrap();
        assert!(media.is_container);
        assert_eq!(frame_insets(media.rect, &opts), (2.0, 16.0));
        // The virtual root works too: its only child is the scan root.
        let all = layout(&t, ROOT, rect, &opts);
        check(&t, ROOT, rect, &opts, &all);
        assert_eq!(all[0].node, c);
        assert_eq!(
            all[0].rect, rect,
            "a single child fills the whole rectangle"
        );
        assert_eq!(all.len(), tiles.len() + 1);
    }

    #[test]
    fn layout_top_level_areas_are_proportional() {
        let (t, c) = sample();
        let rect = RectF::new(0.0, 0.0, 1000.0, 800.0);
        let opts = LayoutOptions::default();
        let tiles = layout(&t, c, rect, &opts);
        let total = t.node(c).size as f64;
        let mut seen = 0;
        for tile in tiles.iter().filter(|x| x.depth == 0) {
            let share = t.node(tile.node).size as f64 / total;
            let expect = share * rect.area() as f64;
            // Snapping to whole pixels moves each edge by at most half a pixel.
            let slack = (tile.rect.w + tile.rect.h) as f64 + 1.0;
            assert!(
                (tile.rect.area() as f64 - expect).abs() <= slack,
                "{}: area {} expected {expect}",
                t.name(tile.node),
                tile.rect.area()
            );
            seen += 1;
        }
        // "Tiny" (3 bytes) is too small to see; the other three are shown and
        // sorted by size, largest first.
        assert_eq!(seen, 3);
        let top: Vec<&str> = tiles
            .iter()
            .filter(|x| x.depth == 0)
            .map(|x| t.name(x.node))
            .collect();
        assert_eq!(top, ["Media", "swap.sys", "Docs"]);
        let area: f32 = tiles
            .iter()
            .filter(|x| x.depth == 0)
            .map(|x| x.rect.area())
            .sum();
        assert!((area - rect.area()).abs() < rect.area() * 0.001);
    }

    #[test]
    fn layout_by_alloc_uses_size_on_disk() {
        let (t, c) = sample();
        let rect = RectF::new(0.0, 0.0, 1000.0, 800.0);
        let by_size = layout(&t, c, rect, &LayoutOptions::default());
        let opts = LayoutOptions {
            by_alloc: true,
            ..Default::default()
        };
        let by_alloc = layout(&t, c, rect, &opts);
        check(&t, c, rect, &opts, &by_alloc);
        let area = |tiles: &[Tile], name: &str| {
            tiles
                .iter()
                .find(|x| t.name(x.node) == name)
                .map(|x| x.rect.area())
                .unwrap_or(0.0)
        };
        // swap.sys is 300,000 bytes but only 100,000 on disk.
        assert!(area(&by_alloc, "swap.sys") < area(&by_size, "swap.sys") * 0.5);
        let expect = 100_000.0 / t.node(c).alloc as f32 * rect.area();
        assert!((area(&by_alloc, "swap.sys") - expect).abs() < expect * 0.02);
        // With size on disk the 3-byte file occupies a whole cluster and shows up.
        assert!(area(&by_alloc, "Tiny") > 0.0);
        assert_eq!(area(&by_size, "Tiny"), 0.0);
    }

    #[test]
    fn layout_free_space_tile() {
        let (t, c) = sample();
        let rect = RectF::new(0.0, 0.0, 800.0, 600.0);
        let used = t.node(c).size;
        let opts = LayoutOptions {
            free_space: used * 3,
            ..Default::default()
        };
        let tiles = layout(&t, c, rect, &opts);
        check(&t, c, rect, &opts, &tiles);
        let free: Vec<&Tile> = tiles.iter().filter(|x| x.node == FREE_SPACE).collect();
        assert_eq!(free.len(), 1);
        assert_eq!(free[0].depth, 0);
        assert!(!free[0].is_container);
        let expect = rect.area() * 0.75;
        assert!((free[0].rect.area() - expect).abs() < expect * 0.01);
        // It is the largest item, so it comes first.
        assert_eq!(tiles[0].node, FREE_SPACE);
        // None without the option, and none below the top level.
        let plain = layout(&t, c, rect, &LayoutOptions::default());
        assert!(plain.iter().all(|x| x.node != FREE_SPACE));
        // An empty folder with free space shows just the free space.
        let empty = tiles_of_empty_folder(&opts);
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].node, FREE_SPACE);
        assert_eq!(empty[0].rect, rect);
    }

    fn tiles_of_empty_folder(opts: &LayoutOptions) -> Vec<Tile> {
        let mut t = Tree::new();
        let r = t.add_root("E:\\", 0);
        t.aggregate();
        layout(&t, r, RectF::new(0.0, 0.0, 800.0, 600.0), opts)
    }

    #[test]
    fn layout_degenerate_inputs() {
        let (t, c) = sample();
        let opts = LayoutOptions::default();
        assert!(tiles_of_empty_folder(&opts).is_empty());
        assert!(layout(&t, c, RectF::new(0.0, 0.0, 0.0, 100.0), &opts).is_empty());
        assert!(layout(&t, c, RectF::new(0.0, 0.0, f32::NAN, 100.0), &opts).is_empty());
        assert!(layout(&t, 9_999_999, RectF::new(0.0, 0.0, 10.0, 10.0), &opts).is_empty());
        // A file as root has nothing below it.
        let file = t
            .children(c)
            .find(|&x| t.name(x) == "swap.sys")
            .expect("file");
        assert!(layout(&t, file, RectF::new(0.0, 0.0, 100.0, 100.0), &opts).is_empty());
        // Removed nodes disappear from the map.
        let mut t2 = t.clone();
        let media = t2.children(c).find(|&x| t2.name(x) == "Media").unwrap();
        t2.remove(media);
        let rect = RectF::new(0.0, 0.0, 640.0, 480.0);
        let tiles = layout(&t2, c, rect, &opts);
        check(&t2, c, rect, &opts, &tiles);
        assert!(tiles.iter().all(|x| t2.name(x.node) != "Media"));
        // Tiny rectangles do not panic and respect min_side.
        for (w, h) in [(1.0, 1.0), (2.0, 500.0), (7.0, 7.0), (40.0, 3.0)] {
            let rect = RectF::new(0.0, 0.0, w, h);
            let tiles = layout(&t, c, rect, &opts);
            check(&t, c, rect, &opts, &tiles);
        }
    }

    /// A deterministic pseudo-random tree: `dirs` folders of `per_dir` files
    /// each, nested a few levels deep.
    fn synthetic(dirs: usize, per_dir: usize) -> (Tree, NodeId) {
        let mut t = Tree::with_capacity(dirs * (per_dir + 1) + 2);
        let root = t.add_root("X:\\", 0);
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let exts = [
            "mkv", "jpg", "dll", "txt", "zip", "rs", "db", "iso", "mp3", "",
        ];
        let mut folders = vec![root];
        for d in 0..dirs {
            let parent = folders[(next() % folders.len() as u64) as usize];
            let dir = t.add(parent, &format!("dir{d}"), flags::DIR, 0, 0, 0);
            folders.push(dir);
            for f in 0..per_dir {
                let r = next();
                // Skewed sizes: mostly small, a few large.
                let size = 1 + (r % 4096) * (1 + (r >> 20) % 64) * (1 + (r >> 40) % 64);
                let ext = exts[(r >> 8) as usize % exts.len()];
                let name = if ext.is_empty() {
                    format!("f{f}")
                } else {
                    format!("f{f}.{ext}")
                };
                t.add(dir, &name, 0, size, (size + 4095) & !4095, 1000);
            }
        }
        t.aggregate();
        (t, root)
    }

    #[test]
    fn layout_respects_max_tiles_and_min_side() {
        let (t, root) = synthetic(400, 50);
        let rect = RectF::new(0.0, 0.0, 1200.0, 700.0);
        let full = layout(&t, root, rect, &LayoutOptions::default());
        assert!(
            full.len() > 2000,
            "expected a dense map, got {}",
            full.len()
        );
        check(&t, root, rect, &LayoutOptions::default(), &full);
        let top_level = full.iter().filter(|x| x.depth == 0).count();
        for max in [1usize, 2, 10, 100, 1000] {
            let opts = LayoutOptions {
                max_tiles: max,
                ..Default::default()
            };
            let tiles = layout(&t, root, rect, &opts);
            assert!(tiles.len() <= max, "{} tiles with max {max}", tiles.len());
            assert!(!tiles.is_empty());
            check(&t, root, rect, &opts, &tiles);
            // The budget cuts depth, not the big top-level items.
            assert_eq!(
                tiles.iter().filter(|x| x.depth == 0).count(),
                top_level.min(max)
            );
            // The tiles are a prefix-closed part of the full layout: the
            // first level is laid out identically.
            for (a, b) in tiles.iter().zip(full.iter()).filter(|(a, _)| a.depth == 0) {
                assert_eq!(a.rect, b.rect);
                assert_eq!(a.node, b.node);
            }
        }
        let none = layout(
            &t,
            root,
            rect,
            &LayoutOptions {
                max_tiles: 0,
                ..Default::default()
            },
        );
        assert!(none.is_empty());
        // A larger min_side gives fewer, larger tiles.
        let coarse_opts = LayoutOptions {
            min_side: 12.0,
            ..Default::default()
        };
        let coarse = layout(&t, root, rect, &coarse_opts);
        check(&t, root, rect, &coarse_opts, &coarse);
        assert!(coarse.len() < full.len());
        assert!(coarse.iter().all(|x| x.rect.w >= 12.0 && x.rect.h >= 12.0));
        // No frame at all: children fill the folder completely.
        let flat_opts = LayoutOptions {
            padding: 0.0,
            header: 0.0,
            ..Default::default()
        };
        let flat = layout(&t, root, rect, &flat_opts);
        check(&t, root, rect, &flat_opts, &flat);
    }

    #[test]
    fn layout_parents_come_before_children() {
        let (t, root) = synthetic(300, 20);
        let rect = RectF::new(0.0, 0.0, 1000.0, 640.0);
        let tiles = layout(&t, root, rect, &LayoutOptions::default());
        let mut seen = std::collections::HashSet::new();
        let mut depth = 0;
        for tile in &tiles {
            let parent = t.node(tile.node).parent;
            assert!(parent == root || seen.contains(&parent));
            seen.insert(tile.node);
            // Breadth first: depth never decreases.
            assert!(tile.depth >= depth);
            depth = tile.depth;
        }
        assert!(depth >= 2, "expected nested folders, max depth {depth}");
    }

    #[test]
    fn layout_of_200k_files_is_fast() {
        let (t, root) = synthetic(2000, 100);
        assert!(t.len() > 200_000);
        let rect = RectF::new(0.0, 0.0, 1200.0, 700.0);
        let opts = LayoutOptions::default();
        let _warm = layout(&t, root, rect, &opts);
        let start = std::time::Instant::now();
        let tiles = layout(&t, root, rect, &opts);
        let took = start.elapsed();
        println!(
            "treemap layout: {} nodes -> {} tiles in {:.2} ms",
            t.len(),
            tiles.len(),
            took.as_secs_f64() * 1000.0
        );
        assert!(tiles.len() <= opts.max_tiles);
        assert!(tiles.len() > 1000);
        check(&t, root, rect, &opts, &tiles);
        assert!(
            took.as_millis() < 1500,
            "layout took {took:?} (unoptimised builds are slow, but not this slow)"
        );
        // One folder with very many files: only the visible ones cost anything.
        let mut flat = Tree::with_capacity(300_001);
        let r = flat.add_root("Y:\\", 0);
        for i in 0..300_000u64 {
            flat.add(r, "f.bin", 0, 1 + (i % 1000) * (i % 7), 4096, 0);
        }
        flat.aggregate();
        let start = std::time::Instant::now();
        let tiles = layout(&flat, r, rect, &opts);
        println!(
            "treemap layout: one folder of 300000 files -> {} tiles in {:.2} ms",
            tiles.len(),
            start.elapsed().as_secs_f64() * 1000.0
        );
        assert!(tiles.len() <= opts.max_tiles);
        check(&flat, r, rect, &opts, &tiles);
    }

    #[test]
    fn layout_of_a_very_deep_chain_does_not_overflow() {
        let mut t = Tree::new();
        let root = t.add_root("Z:\\", 0);
        let mut cur = root;
        for i in 0..5000 {
            cur = t.add(cur, &format!("level{i}"), flags::DIR, 0, 0, 0);
        }
        t.add(cur, "bottom.bin", 0, 123_456, 126_976, 0);
        t.aggregate();
        let rect = RectF::new(0.0, 0.0, 800.0, 600.0);
        // With frames the chain ends when the frames have eaten the space ...
        let opts = LayoutOptions::default();
        let tiles = layout(&t, root, rect, &opts);
        check(&t, root, rect, &opts, &tiles);
        assert!(tiles.len() > 10 && tiles.len() < 5000);
        assert!(!tiles.last().unwrap().is_container);
        // ... and without frames it goes all the way down to the file.
        let opts = LayoutOptions {
            padding: 0.0,
            header: 0.0,
            max_tiles: 100_000,
            ..Default::default()
        };
        let tiles = layout(&t, root, rect, &opts);
        assert_eq!(tiles.len(), 5001);
        assert_eq!(t.name(tiles.last().unwrap().node), "bottom.bin");
        assert_eq!(tiles.last().unwrap().rect, rect);
        // Depth saturates instead of wrapping for absurd nesting.
        assert_eq!(tiles.last().unwrap().depth, 5000);
        // And the budget cuts it short cleanly.
        let opts = LayoutOptions {
            max_tiles: 50,
            ..opts
        };
        let tiles = layout(&t, root, rect, &opts);
        assert_eq!(tiles.len(), 50);
        assert!(!tiles.last().unwrap().is_container);
    }
}
