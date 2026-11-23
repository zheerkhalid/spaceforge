//! The treemap widget: paints a layout from `crate::treemap`, coloured by
//! file type, with hover details, selection, and zoom gestures.
//!
//! The layout is computed in physical pixels (so every edge lands on a pixel
//! at any display scale), cached, and painted as one mesh that is rebuilt
//! only when the layout, the highlight or the theme changes.

use super::bidi;
use super::theme::{pal, regular, semibold, Palette};
use super::widgets;
use crate::filetypes::{ext_rgb, Category};
use crate::tree::{NodeId, Tree, NONE};
use crate::treemap::{self, LayoutOptions, RectF, Tile, FREE_SPACE};
use crate::util::{fmt_count, fmt_date, fmt_percent, fmt_size, percent};
use eframe::egui::{
    self, pos2, vec2, Color32, CornerRadius, Mesh, Pos2, Rect, Response, RichText, Sense, Shape,
    Stroke, StrokeKind, Ui,
};
use std::collections::HashMap;
use std::sync::Arc;

/// What to draw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TreemapParams {
    /// The folder whose contents fill the widget.
    pub root: NodeId,
    /// Outlined when visible.
    pub selected: Option<NodeId>,
    /// Weigh by size on disk instead of logical size.
    pub by_alloc: bool,
    /// Free bytes to show as an extra block; 0 = none.
    pub free_space: u64,
    /// When set, everything else is dimmed.
    pub highlight_ext: Option<u16>,
    pub highlight_category: Option<Category>,
    /// Local UTC offset in seconds, for the dates in the hover card.
    pub utc_offset: i64,
}

/// What happened this frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TreemapOutput {
    /// The file or folder under the pointer.
    pub hovered: Option<NodeId>,
    pub clicked: Option<NodeId>,
    /// Double click: the caller zooms into the folder (or the file's folder).
    pub double_clicked: Option<NodeId>,
    /// Right click: the caller opens its context menu for this node.
    pub context: Option<NodeId>,
    /// The user asked to go up one level (e.g. mouse back button or scroll out).
    pub zoom_out: bool,
}

/// Everything the layout depends on.
#[derive(Clone, Copy, PartialEq, Eq)]
struct LayoutKey {
    generation: u64,
    root: NodeId,
    width: u32,
    height: u32,
    by_alloc: bool,
    free_space: u64,
    scale: u32,
}

/// Everything the colours of the cached mesh depend on (besides the layout).
#[derive(Clone, Copy, PartialEq)]
struct MeshKey {
    origin: [u32; 2],
    highlight_ext: Option<u16>,
    highlight_category: Option<Category>,
    dark: bool,
}

/// Keeps the cached layout between frames.
#[derive(Default)]
pub struct TreemapView {
    key: Option<LayoutKey>,
    opts: LayoutOptions,
    tiles: Vec<Tile>,
    /// Node to tile index, for finding the selection.
    index: HashMap<NodeId, u32>,
    /// Tiles that are large enough to carry text.
    labelled: Vec<u32>,
    mesh_key: Option<MeshKey>,
    mesh: Option<Arc<Mesh>>,
    /// Time of the last scroll-zoom, to turn one wheel gesture into one step.
    last_zoom: f64,
}

/// Minimum size (points) of a file block that shows its name.
const LABEL_MIN: egui::Vec2 = vec2(46.0, 19.0);
const INK_DARK: Color32 = Color32::from_rgb(0x10, 0x12, 0x1a);

/// Conversion from layout pixels to screen points.
#[derive(Clone, Copy)]
struct Geo {
    origin: Pos2,
    ppp: f32,
    /// Gap between neighbouring tiles, in pixels.
    gap: f32,
}

impl Geo {
    /// The painted part of a tile: its rectangle without the gap on the
    /// right and at the bottom.
    fn rect(&self, r: RectF) -> Rect {
        let x1 = (r.x + r.w - self.gap).max(r.x + 1.0);
        let y1 = (r.y + r.h - self.gap).max(r.y + 1.0);
        Rect::from_min_max(
            self.origin + vec2(r.x, r.y) / self.ppp,
            self.origin + vec2(x1, y1) / self.ppp,
        )
    }
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(f(a.r(), b.r()), f(a.g(), b.g()), f(a.b(), b.b()))
}

/// Relative luminance (0 = black, 1 = white).
fn luminance(c: Color32) -> f32 {
    let lin = |v: u8| {
        let v = v as f32 / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r()) + 0.7152 * lin(c.g()) + 0.0722 * lin(c.b())
}

/// White or dark text, whichever reads better on `fill`.
fn ink_on(fill: Color32) -> Color32 {
    if luminance(fill) < 0.27 {
        Color32::WHITE
    } else {
        INK_DARK
    }
}

/// The colours of one theme that are not file-type colours.
#[derive(Clone, Copy)]
struct Tones {
    frame_fill: Color32,
    frame_edge: Color32,
    folder: Color32,
    free_fill: Color32,
    dim_towards: Color32,
}

fn tones(p: &Palette) -> Tones {
    Tones {
        frame_fill: p.bg,
        frame_edge: p.border,
        folder: mix(p.card, p.faint, if p.dark { 0.42 } else { 0.38 }),
        free_fill: mix(p.card, p.bg, 0.5),
        dim_towards: p.card,
    }
}

fn file_color(tree: &Tree, id: NodeId) -> Color32 {
    let n = tree.node(id);
    let c = ext_rgb(tree.ext_name(n.ext), tree.ext_category(n.ext));
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Does this leaf tile stay bright under the current highlight?
fn matches(tree: &Tree, id: NodeId, params: &TreemapParams) -> bool {
    if params.highlight_ext.is_none() && params.highlight_category.is_none() {
        return true;
    }
    let n = tree.node(id);
    if n.is_dir() {
        return false;
    }
    params.highlight_ext.is_none_or(|e| n.ext == e)
        && params
            .highlight_category
            .is_none_or(|c| tree.ext_category(n.ext) == c)
}

fn quad(mesh: &mut Mesh, r: Rect, top: Color32, bottom: Color32) {
    let i = mesh.vertices.len() as u32;
    mesh.colored_vertex(r.left_top(), top);
    mesh.colored_vertex(r.right_top(), top);
    mesh.colored_vertex(r.right_bottom(), bottom);
    mesh.colored_vertex(r.left_bottom(), bottom);
    mesh.add_triangle(i, i + 1, i + 2);
    mesh.add_triangle(i, i + 2, i + 3);
}

impl TreemapView {
    /// Fills the available space of `ui`. Returns the widget response (the
    /// caller attaches its context menu to it) and what happened.
    pub fn show(
        &mut self,
        ui: &mut Ui,
        tree: &Tree,
        params: &TreemapParams,
    ) -> (Response, TreemapOutput) {
        let (rect, response) = ui.allocate_exact_size(ui.available_size(), Sense::click());
        let mut out = TreemapOutput::default();
        if !ui.is_rect_visible(rect) || !tree.is_live(params.root) {
            return (response, out);
        }
        let p = pal(ui);
        let ppp = ui.pixels_per_point().max(0.25);
        // Whole physical pixels inside the widget.
        let min_px = [(rect.left() * ppp).ceil(), (rect.top() * ppp).ceil()];
        let max_px = [(rect.right() * ppp).floor(), (rect.bottom() * ppp).floor()];
        let width = (max_px[0] - min_px[0]).max(0.0);
        let height = (max_px[1] - min_px[1]).max(0.0);
        let geo = Geo {
            origin: pos2(min_px[0] / ppp, min_px[1] / ppp),
            ppp,
            gap: ppp.round().max(1.0),
        };

        let key = LayoutKey {
            generation: tree.generation(),
            root: params.root,
            width: width as u32,
            height: height as u32,
            by_alloc: params.by_alloc,
            free_space: params.free_space,
            scale: ppp.to_bits(),
        };
        if self.key != Some(key) {
            self.relayout(tree, key, geo);
        }

        let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        if self.tiles.is_empty() {
            painter.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "This folder is empty",
                regular(14.0),
                p.muted,
            );
            self.gestures(ui, &response, None, &mut out);
            return (response, out);
        }

        // ---- fills (cached)
        let mesh_key = MeshKey {
            origin: [geo.origin.x.to_bits(), geo.origin.y.to_bits()],
            highlight_ext: params.highlight_ext,
            highlight_category: params.highlight_category,
            dark: p.dark,
        };
        if self.mesh_key != Some(mesh_key) || self.mesh.is_none() {
            self.mesh = Some(Arc::new(self.build_mesh(tree, geo, &p, params)));
            self.mesh_key = Some(mesh_key);
        }
        if let Some(mesh) = &self.mesh {
            painter.add(Shape::Mesh(mesh.clone()));
        }

        // ---- text
        self.paint_labels(ui, &painter, tree, geo, &p, params);

        // ---- pointer
        let pointer = response
            .hover_pos()
            .or_else(|| response.interact_pointer_pos())
            .filter(|pos| rect.contains(*pos));
        let hit = pointer.and_then(|pos| self.hit(geo, pos));
        let hit_node = hit
            .map(|i| self.tiles[i].node)
            .filter(|&n| n != FREE_SPACE && tree.is_live(n));
        out.hovered = if response.hovered() { hit_node } else { None };

        // ---- selection and hover outlines
        if let Some(i) = params
            .selected
            .and_then(|s| self.visible_tile_of(tree, s, params.root))
        {
            let r = geo.rect(self.tiles[i].rect);
            let (outer, inner) = if p.dark {
                (Color32::WHITE, INK_DARK)
            } else {
                (p.accent, Color32::WHITE)
            };
            painter.rect_stroke(
                r.shrink(2.0),
                CornerRadius::ZERO,
                Stroke::new(1.0_f32, inner),
                StrokeKind::Inside,
            );
            painter.rect_stroke(
                r,
                CornerRadius::ZERO,
                Stroke::new(2.0_f32, outer),
                StrokeKind::Inside,
            );
        }
        if let (Some(i), true) = (hit, response.hovered()) {
            let r = geo.rect(self.tiles[i].rect);
            let c = if p.dark { Color32::WHITE } else { INK_DARK };
            painter.rect_stroke(
                r,
                CornerRadius::ZERO,
                Stroke::new(1.0_f32, c.gamma_multiply(0.85)),
                StrokeKind::Inside,
            );
        }

        // ---- clicks
        if response.clicked() {
            out.clicked = hit_node;
        }
        if response.double_clicked() {
            out.double_clicked = hit_node;
        }
        if response.secondary_clicked() {
            out.context = hit_node;
        }
        let top_folder = pointer.and_then(|pos| self.top_level_folder(tree, geo, pos));
        self.gestures(ui, &response, top_folder, &mut out);

        // ---- hover card
        if let (Some(i), true) = (hit, response.hovered()) {
            let quiet = ui.ctx().memory(|m| m.any_popup_open())
                || ui.input(|inp| inp.pointer.any_down())
                || response.context_menu_opened();
            if !quiet {
                let tile = self.tiles[i];
                egui::show_tooltip_at_pointer(
                    ui.ctx(),
                    ui.layer_id(),
                    response.id.with("treemap-card"),
                    |ui| hover_card(ui, tree, tile.node, params),
                );
            }
        }
        (response, out)
    }

    /// Drops the cached layout (the caller does this when it knows better
    /// than the cache key, e.g. after a theme change).
    #[allow(dead_code)] // for callers; the cache key covers the usual cases
    pub fn invalidate(&mut self) {
        self.key = None;
        self.mesh_key = None;
        self.mesh = None;
    }

    fn relayout(&mut self, tree: &Tree, key: LayoutKey, geo: Geo) {
        let ppp = geo.ppp;
        self.opts = LayoutOptions {
            by_alloc: key.by_alloc,
            min_side: (3.0 * ppp).round().max(2.0).max(geo.gap + 1.0),
            max_tiles: 30_000,
            padding: geo.gap * 2.0,
            header: (17.0 * ppp).round(),
            free_space: key.free_space,
        };
        // Every tile gives up `gap` pixels on its right and bottom; the outer
        // rectangle is extended by the same amount so the map ends flush.
        let area = RectF::new(
            0.0,
            0.0,
            key.width as f32 + geo.gap,
            key.height as f32 + geo.gap,
        );
        self.tiles = if key.width >= 4 && key.height >= 4 {
            treemap::layout(tree, key.root, area, &self.opts)
        } else {
            Vec::new()
        };
        self.index.clear();
        self.index.reserve(self.tiles.len());
        self.labelled.clear();
        let min_w = LABEL_MIN.x * ppp;
        let min_h = LABEL_MIN.y * ppp;
        for (i, t) in self.tiles.iter().enumerate() {
            self.index.insert(t.node, i as u32);
            let wants_text = if t.is_container {
                treemap::frame_insets(t.rect, &self.opts).1 > 0.0
            } else {
                t.rect.w >= min_w && t.rect.h >= min_h
            };
            if wants_text {
                self.labelled.push(i as u32);
            }
        }
        self.key = Some(key);
        self.mesh_key = None;
        self.mesh = None;
    }

    fn build_mesh(&self, tree: &Tree, geo: Geo, p: &Palette, params: &TreemapParams) -> Mesh {
        let tn = tones(p);
        let edge = geo.gap / geo.ppp;
        let mut mesh = Mesh::default();
        mesh.reserve_vertices(self.tiles.len() * 4 + 64);
        mesh.reserve_triangles(self.tiles.len() * 2 + 32);
        let highlighting = params.highlight_ext.is_some() || params.highlight_category.is_some();
        for t in &self.tiles {
            let r = geo.rect(t.rect);
            if t.node == FREE_SPACE {
                quad(&mut mesh, r, tn.frame_edge, tn.frame_edge);
                if r.width() > edge * 2.0 && r.height() > edge * 2.0 {
                    quad(&mut mesh, r.shrink(edge), tn.free_fill, tn.free_fill);
                }
                continue;
            }
            if t.is_container {
                // A one-pixel frame around a quiet background.
                quad(&mut mesh, r, tn.frame_edge, tn.frame_edge);
                if r.width() > edge * 2.0 && r.height() > edge * 2.0 {
                    quad(&mut mesh, r.shrink(edge), tn.frame_fill, tn.frame_fill);
                }
                continue;
            }
            let is_dir = tree.node(t.node).is_dir();
            let base = if is_dir {
                tn.folder
            } else {
                file_color(tree, t.node)
            };
            if highlighting && !matches(tree, t.node, params) {
                let c = mix(base, tn.dim_towards, 0.84);
                quad(&mut mesh, r, c, c);
            } else if is_dir {
                quad(&mut mesh, r, base, mix(base, tn.dim_towards, 0.18));
            } else {
                // A light-to-dark sweep gives the blocks a little body.
                quad(
                    &mut mesh,
                    r,
                    mix(base, Color32::WHITE, 0.09),
                    mix(base, Color32::BLACK, 0.13),
                );
            }
        }
        mesh
    }

    fn paint_labels(
        &self,
        ui: &Ui,
        painter: &egui::Painter,
        tree: &Tree,
        geo: Geo,
        p: &Palette,
        params: &TreemapParams,
    ) {
        let tn = tones(p);
        let ppp = geo.ppp;
        for &i in &self.labelled {
            let t = self.tiles[i as usize];
            let r = geo.rect(t.rect);
            if t.node == FREE_SPACE {
                self.paint_free_space(ui, painter, r, p, params.free_space);
                continue;
            }
            let n = tree.node(t.node);
            if t.is_container {
                let (pad, header) = treemap::frame_insets(t.rect, &self.opts);
                let strip = Rect::from_min_max(
                    pos2(r.left() + pad / ppp + 4.0, r.top() + pad / ppp),
                    pos2(
                        r.right() - pad / ppp - 4.0,
                        r.top() + (pad + header) / ppp + 0.5,
                    ),
                );
                if strip.width() < 24.0 {
                    continue;
                }
                let name_color = if t.depth == 0 { p.text } else { p.muted };
                let size_text = fmt_size(if params.by_alloc { n.alloc } else { n.size });
                let size = painter.layout_no_wrap(size_text, regular(11.0), p.faint);
                let mut name_width = strip.width();
                if strip.width() >= size.size().x + 64.0 {
                    name_width -= size.size().x + 10.0;
                    painter.galley(
                        pos2(
                            strip.right() - size.size().x,
                            strip.center().y - size.size().y / 2.0,
                        ),
                        size,
                        p.faint,
                    );
                }
                let label = tree.name(t.node);
                let name_rect = Rect::from_min_size(strip.min, vec2(name_width, strip.height()));
                if bidi::needs_native(label)
                    && bidi::paint_with(
                        ui.ctx(),
                        painter,
                        name_rect,
                        label,
                        11.5,
                        true,
                        name_color,
                        false,
                    )
                    .is_some()
                {
                    continue;
                }
                let name = widgets::elided(ui, label, semibold(11.5), name_color, name_width);
                painter.galley(
                    pos2(strip.left(), strip.center().y - name.size().y / 2.0),
                    name,
                    name_color,
                );
                continue;
            }
            // A file, or a folder shown as one block.
            let lit = matches(tree, t.node, params);
            let fill = if n.is_dir() {
                tn.folder
            } else {
                file_color(tree, t.node)
            };
            let ink = if !lit {
                p.faint.gamma_multiply(0.7)
            } else {
                ink_on(fill)
            };
            let label = tree.name(t.node);
            let name = widgets::elided(ui, label, semibold(11.5), ink, r.width() - 10.0);
            let line = name.size().y;
            let native = bidi::needs_native(label)
                && bidi::paint_with(
                    ui.ctx(),
                    painter,
                    Rect::from_min_size(
                        pos2(r.left() + 5.0, r.top() + 3.0),
                        vec2(r.width() - 10.0, line),
                    ),
                    label,
                    11.5,
                    true,
                    ink,
                    false,
                )
                .is_some();
            if !native {
                painter.galley(pos2(r.left() + 5.0, r.top() + 3.0), name, ink);
            }
            if r.height() >= 8.0 + line * 2.0 {
                let text = fmt_size(if params.by_alloc { n.alloc } else { n.size });
                let soft = ink.gamma_multiply(0.78);
                let size = widgets::elided(ui, &text, regular(10.5), soft, r.width() - 10.0);
                painter.galley(pos2(r.left() + 5.0, r.top() + 2.0 + line), size, soft);
            }
        }
        // The free-space block is hatched even when it is too small for text.
        if let Some(&i) = self.index.get(&FREE_SPACE) {
            let t = self.tiles[i as usize];
            if !self.labelled.contains(&i) {
                self.paint_free_space(ui, painter, geo.rect(t.rect), p, 0);
            }
        }
    }

    /// Diagonal hatching and, when `bytes` is non-zero and there is room, the label.
    fn paint_free_space(&self, ui: &Ui, painter: &egui::Painter, r: Rect, p: &Palette, bytes: u64) {
        let inner = r.shrink(1.0);
        if inner.width() < 4.0 || inner.height() < 4.0 {
            return;
        }
        let stroke = Stroke::new(1.0_f32, p.border.gamma_multiply(0.75));
        let step = 9.0;
        // Lines x - y = c, clipped to the block.
        let (w, h) = (inner.width(), inner.height());
        let mut c = -h + step * 0.5;
        while c < w {
            let (x0, y0) = if c >= 0.0 { (c, 0.0) } else { (0.0, -c) };
            let d = (w - x0).min(h - y0);
            if d > 0.5 {
                painter.line_segment(
                    [inner.min + vec2(x0, y0), inner.min + vec2(x0 + d, y0 + d)],
                    stroke,
                );
            }
            c += step;
        }
        if bytes == 0 || r.width() < 78.0 || r.height() < 22.0 {
            return;
        }
        // A plate behind the text keeps it readable on the hatching.
        let title = widgets::elided(ui, "Free space", semibold(11.5), p.muted, r.width() - 18.0);
        let size = painter.layout_no_wrap(fmt_size(bytes), regular(10.5), p.faint);
        let two = r.height() >= 44.0;
        let text_w = if two {
            title.size().x.max(size.size().x)
        } else {
            title.size().x
        };
        let text_h = if two {
            title.size().y + size.size().y
        } else {
            title.size().y
        };
        let plate = Rect::from_min_size(r.min + vec2(4.0, 4.0), vec2(text_w + 12.0, text_h + 6.0));
        painter.rect_filled(plate, CornerRadius::same(5), mix(p.card, p.bg, 0.5));
        let line = title.size().y;
        painter.galley(plate.min + vec2(6.0, 3.0), title, p.muted);
        if two {
            painter.galley(plate.min + vec2(6.0, 3.0 + line), size, p.faint);
        }
    }

    /// Index of the deepest tile under `pos`.
    fn hit(&self, geo: Geo, pos: Pos2) -> Option<usize> {
        let px = (pos.x - geo.origin.x) * geo.ppp;
        let py = (pos.y - geo.origin.y) * geo.ppp;
        // Children come after their parents, so the last match is the deepest.
        self.tiles.iter().rposition(|t| t.rect.contains(px, py))
    }

    /// The first-level folder under `pos` (the target of "zoom in one step").
    fn top_level_folder(&self, tree: &Tree, geo: Geo, pos: Pos2) -> Option<NodeId> {
        let px = (pos.x - geo.origin.x) * geo.ppp;
        let py = (pos.y - geo.origin.y) * geo.ppp;
        self.tiles
            .iter()
            .take_while(|t| t.depth == 0)
            .find(|t| t.rect.contains(px, py))
            .map(|t| t.node)
            .filter(|&n| n != FREE_SPACE && tree.is_live(n) && tree.node(n).is_dir())
    }

    /// The tile that shows `node`: its own, or the nearest ancestor's.
    fn visible_tile_of(&self, tree: &Tree, node: NodeId, root: NodeId) -> Option<usize> {
        if !tree.is_live(node) {
            return None;
        }
        let mut cur = node;
        while cur != NONE && cur != root {
            if let Some(&i) = self.index.get(&cur) {
                return Some(i as usize);
            }
            cur = tree.node(cur).parent;
        }
        None
    }

    /// Mouse "back" button and Ctrl+wheel.
    fn gestures(
        &mut self,
        ui: &Ui,
        response: &Response,
        zoom_target: Option<NodeId>,
        out: &mut TreemapOutput,
    ) {
        if !response.hovered() {
            return;
        }
        let (back, zoom, now) = ui.input(|i| {
            (
                i.pointer.button_clicked(egui::PointerButton::Extra1),
                i.zoom_delta(),
                i.time,
            )
        });
        if back {
            out.zoom_out = true;
        }
        if (zoom - 1.0).abs() > 0.001 && now - self.last_zoom > 0.3 {
            if zoom < 1.0 {
                out.zoom_out = true;
                self.last_zoom = now;
            } else if out.double_clicked.is_none() && zoom_target.is_some() {
                out.double_clicked = zoom_target;
                self.last_zoom = now;
            }
        }
    }
}

/// The contents of the hover card of one tile.
fn hover_card(ui: &mut Ui, tree: &Tree, node: NodeId, params: &TreemapParams) {
    let p = pal(ui);
    ui.set_max_width(360.0);
    ui.spacing_mut().item_spacing = vec2(8.0, 3.0);
    let root = tree.node(params.root);
    let whole = if params.by_alloc {
        root.alloc
    } else {
        root.size
    };
    let row = |ui: &mut Ui, key: &str, value: String| {
        ui.label(RichText::new(key).font(regular(12.0)).color(p.faint));
        ui.label(RichText::new(value).font(regular(12.5)).color(p.text));
        ui.end_row();
    };
    if node == FREE_SPACE {
        ui.label(RichText::new("Free space").font(semibold(13.5)));
        egui::Grid::new("treemap-card-grid")
            .num_columns(2)
            .min_row_height(15.0)
            .spacing(vec2(14.0, 3.0))
            .show(ui, |ui| {
                row(ui, "Available", fmt_size(params.free_space));
                row(
                    ui,
                    "Share",
                    format!(
                        "{} of the drive",
                        fmt_percent(percent(
                            params.free_space,
                            whole.saturating_add(params.free_space)
                        ))
                    ),
                );
            });
        return;
    }
    if !tree.is_live(node) {
        return;
    }
    let n = tree.node(node);
    ui.horizontal(|ui| {
        let (dot, _) = ui.allocate_exact_size(vec2(10.0, 16.0), Sense::hover());
        let color = if n.is_dir() {
            tones(&p).folder
        } else {
            file_color(tree, node)
        };
        ui.painter().rect_filled(
            Rect::from_center_size(dot.center(), vec2(10.0, 10.0)),
            CornerRadius::same(3),
            color,
        );
        widgets::path_label_wrapped(ui, tree.name(node), 13.5, true, p.text);
    });
    widgets::path_label_wrapped(ui, &tree.path(node), 11.5, false, p.muted);
    ui.add_space(3.0);
    egui::Grid::new("treemap-card-grid")
        .num_columns(2)
        .min_row_height(15.0)
        .spacing(vec2(14.0, 3.0))
        .show(ui, |ui| {
            row(ui, "Size", fmt_size(n.size));
            row(ui, "On disk", fmt_size(n.alloc));
            if n.is_dir() {
                row(
                    ui,
                    "Contains",
                    format!(
                        "{} {}, {} {}",
                        fmt_count(n.files as u64),
                        if n.files == 1 { "file" } else { "files" },
                        fmt_count(n.dirs as u64),
                        if n.dirs == 1 { "folder" } else { "folders" },
                    ),
                );
            } else {
                let ext = tree.ext_name(n.ext);
                let cat = tree.ext_category(n.ext).label();
                row(
                    ui,
                    "Type",
                    if ext.is_empty() {
                        format!("{cat} (no extension)")
                    } else {
                        format!(".{ext} · {cat}")
                    },
                );
            }
            let part = if params.by_alloc { n.alloc } else { n.size };
            let of = if params.free_space > 0 {
                "of the used space"
            } else {
                "of this view"
            };
            row(
                ui,
                "Share",
                format!("{} {of}", fmt_percent(percent(part, whole))),
            );
            let date = fmt_date(n.mtime, params.utc_offset);
            if !date.is_empty() {
                row(ui, "Modified", date);
            }
        });
}

/// A compact legend of the file-type categories that occur below `root`,
/// largest first, laid out horizontally with wrapping. Returns the category
/// that was clicked, if any; `active` is drawn highlighted.
pub fn legend(
    ui: &mut Ui,
    tree: &Tree,
    stats: &[crate::analysis::CategoryStat],
    active: Option<Category>,
) -> Option<Category> {
    let _ = tree;
    let p = pal(ui);
    let label_font = regular(12.5);
    let size_font = regular(12.0);
    struct Item {
        category: Category,
        label: Arc<egui::Galley>,
        size: Arc<egui::Galley>,
        files: u64,
        bytes: u64,
    }
    let items: Vec<Item> = stats
        .iter()
        .filter(|s| s.size > 0 || s.alloc > 0)
        .map(|s| {
            let dim = active.is_some() && active != Some(s.category);
            let text = if dim { p.faint } else { p.text };
            let soft = if dim { p.faint } else { p.muted };
            Item {
                category: s.category,
                label: ui.painter().layout_no_wrap(
                    s.category.label().to_string(),
                    label_font.clone(),
                    text,
                ),
                size: ui
                    .painter()
                    .layout_no_wrap(fmt_size(s.size), size_font.clone(), soft),
                files: s.files,
                bytes: s.size,
            }
        })
        .collect();
    if items.is_empty() {
        return None;
    }
    // square + gaps + paddings around the texts
    let base = 8.0 + 10.0 + 7.0 + 9.0;
    let gap = 2.0;
    let available = ui.available_width();
    let wraps = ui.layout().main_wrap();
    // When the row is too narrow for everything, the smaller categories lose
    // their size first (it stays in the hover text), then the smallest
    // categories are left out. A wrapping layout shows everything.
    let plain: f32 = items.iter().map(|i| base + i.label.size().x + gap).sum();
    let mut spare = available - plain + gap;
    let mut sized = 0usize;
    for item in &items {
        let extra = 6.0 + item.size.size().x;
        if !wraps && spare < extra {
            break;
        }
        spare -= extra;
        sized += 1;
    }
    let row_h = 26.0;
    let mut clicked = None;
    let mut used = 0.0;
    ui.spacing_mut().item_spacing.x = gap;
    for (k, item) in items.iter().enumerate() {
        let with_sizes = k < sized;
        let w = base
            + item.label.size().x
            + if with_sizes {
                6.0 + item.size.size().x
            } else {
                0.0
            };
        if !wraps && used + w > available + 0.5 {
            break;
        }
        used += w + gap;
        let (rect, resp) = ui.allocate_exact_size(vec2(w, row_h), Sense::click());
        let is_active = active == Some(item.category);
        let dim = active.is_some() && !is_active;
        if is_active {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), p.selected);
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(8),
                Stroke::new(1.0_f32, p.accent.gamma_multiply(0.7)),
                StrokeKind::Inside,
            );
        } else if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), p.hover);
        }
        let rgb = item.category.rgb();
        let mut color = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
        if dim {
            color = mix(color, p.bg, 0.62);
        }
        let square = Rect::from_center_size(
            pos2(rect.left() + 8.0 + 5.0, rect.center().y),
            vec2(10.0, 10.0),
        );
        ui.painter()
            .rect_filled(square, CornerRadius::same(3), color);
        let x = square.right() + 7.0;
        let label_w = item.label.size().x;
        ui.painter().galley(
            pos2(x, rect.center().y - item.label.size().y / 2.0),
            item.label.clone(),
            p.text,
        );
        if with_sizes {
            ui.painter().galley(
                pos2(
                    x + label_w + 6.0,
                    rect.center().y - item.size.size().y / 2.0,
                ),
                item.size.clone(),
                p.muted,
            );
        }
        let resp = resp
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text(format!(
                "{}: {} in {} files. Click to {} this type in the map.",
                item.category.label(),
                fmt_size(item.bytes),
                fmt_count(item.files),
                if is_active {
                    "stop highlighting"
                } else {
                    "highlight"
                },
            ));
        if resp.clicked() {
            clicked = Some(item.category);
        }
    }
    clicked
}
