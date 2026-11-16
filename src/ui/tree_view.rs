//! The Folders tab (sortable tree table with an optional treemap pane) and
//! the full-size Treemap tab.

use super::app::{Action, App, Msg};
use super::theme::{pal, regular, semibold, Icon, Palette};
use super::treemap_view::{self, TreemapParams};
use super::widgets;
use crate::export::{self, ExportOptions, Format};
use crate::tree::{flags, Node, NodeId, Tree, NONE, ROOT};
use crate::util::{fmt_count, fmt_date, fmt_percent, fmt_size, is_drive_root, percent};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, Color32, CornerRadius, Key, Layout, Rect, RichText, Sense,
    Stroke, Ui,
};

const ROW_H: f32 = 30.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TreeCol {
    Name,
    Percent,
    Size,
    Alloc,
    Files,
    Dirs,
    Modified,
}

struct Columns {
    name: f32,
    percent: f32,
    size: f32,
    alloc: f32,
    files: f32,
    dirs: f32,
    modified: f32,
}

impl Columns {
    fn for_width(width: f32) -> Columns {
        let mut c = Columns {
            name: 0.0,
            percent: 150.0,
            size: 92.0,
            alloc: 92.0,
            files: 84.0,
            dirs: 78.0,
            modified: 104.0,
        };
        let mut rest = width - 12.0 - c.percent - c.size - c.alloc - c.files - c.dirs - c.modified;
        if rest < 260.0 {
            rest += c.dirs;
            c.dirs = 0.0;
        }
        if rest < 260.0 {
            rest += c.modified;
            c.modified = 0.0;
        }
        c.name = rest.max(160.0);
        c
    }
}

/// Sorts sibling nodes the way a column asks for.
pub(super) fn sort_nodes(
    tree: &Tree,
    ids: &mut [NodeId],
    col: TreeCol,
    ascending: bool,
    by_alloc: bool,
) {
    let key = |n: &Node| -> u64 {
        match col {
            TreeCol::Percent => {
                if by_alloc {
                    n.alloc
                } else {
                    n.size
                }
            }
            TreeCol::Size => n.size,
            TreeCol::Alloc => n.alloc,
            TreeCol::Files => n.files as u64,
            TreeCol::Dirs => n.dirs as u64,
            TreeCol::Modified => n.mtime.max(0) as u64,
            TreeCol::Name => 0,
        }
    };
    if col == TreeCol::Name {
        // Folders first, then by name without regard to case.
        ids.sort_by_cached_key(|&id| (!tree.node(id).is_dir(), tree.name(id).to_lowercase()));
        if !ascending {
            ids.reverse();
        }
    } else if ascending {
        ids.sort_unstable_by_key(|&id| (key(tree.node(id)), id));
    } else {
        ids.sort_unstable_by_key(|&id| (std::cmp::Reverse(key(tree.node(id))), id));
    }
}

/// The small words after a name: link, compressed, and so on.
pub(super) fn flag_badges(p: &Palette, n: &Node) -> Vec<(&'static str, Color32)> {
    let mut v = Vec::new();
    if n.has(flags::DENIED) {
        v.push(("no access", p.danger));
    }
    if n.has(flags::REPARSE) {
        v.push(("link", p.info));
    }
    if n.has(flags::HARDLINK) {
        v.push(("hard link", p.info));
    }
    if n.has(flags::OFFLINE) {
        v.push(("cloud", p.info));
    }
    if n.has(flags::COMPRESSED) {
        v.push(("compressed", p.good));
    }
    if n.has(flags::SPARSE) && !n.has(flags::OFFLINE) {
        v.push(("sparse", p.muted));
    }
    v
}

/// The colour of a file's type, as used in the treemap.
pub(super) fn node_color(tree: &Tree, id: NodeId) -> Color32 {
    let n = tree.node(id);
    let c = crate::filetypes::ext_rgb(tree.ext_name(n.ext), tree.ext_category(n.ext));
    Color32::from_rgb(c[0], c[1], c[2])
}

/// Paints the icon of a node (folder glyph or a dot in the type colour)
/// centred at `center`.
pub(super) fn paint_node_icon(ui: &Ui, center: egui::Pos2, tree: &Tree, id: NodeId) {
    let p = pal(ui);
    let n = tree.node(id);
    if n.is_dir() {
        let (icon, color) = if n.has(flags::ROOT) {
            (Icon::DRIVE, p.accent)
        } else if n.has(flags::REPARSE) {
            (Icon::LINK, p.info)
        } else if n.has(flags::DENIED) {
            (Icon::LOCK, p.danger)
        } else {
            (Icon::FOLDER, p.warn)
        };
        ui.painter().text(
            center,
            Align2::CENTER_CENTER,
            icon.glyph(),
            regular(15.0),
            color,
        );
    } else {
        let r = Rect::from_center_size(center, vec2(10.0, 12.0));
        ui.painter()
            .rect_filled(r, CornerRadius::same(3), node_color(tree, id));
    }
}

impl App {
    fn rebuild_tree_rows(&mut self, tree: &Tree) {
        self.tree_rows.clear();
        let (col, asc) = self.tree_sort;
        let by_alloc = self.settings.by_alloc;
        let mut tops: Vec<NodeId> = if self.scope == ROOT {
            tree.roots()
        } else {
            vec![self.scope]
        };
        if self.scope == ROOT {
            sort_nodes(tree, &mut tops, col, asc, by_alloc);
        }
        let mut stack: Vec<(NodeId, u16)> = tops.into_iter().rev().map(|id| (id, 0)).collect();
        let mut kids: Vec<NodeId> = Vec::new();
        while let Some((id, depth)) = stack.pop() {
            self.tree_rows.push((id, depth));
            let open = self.expanded.contains(&id) || (depth == 0 && self.scope != ROOT);
            if open && tree.node(id).is_dir() {
                kids.clear();
                kids.extend(tree.children(id));
                sort_nodes(tree, &mut kids, col, asc, by_alloc);
                stack.extend(kids.iter().rev().map(|&k| (k, depth + 1)));
            }
        }
        self.tree_rows_dirty = false;
    }

    fn tree_keys(&mut self, ui: &Ui, tree: &Tree) {
        if ui.ctx().wants_keyboard_input() || self.confirm.is_some() || self.about_open {
            return;
        }
        let (up, down, left, right, enter, home, end) = ui.input(|i| {
            (
                i.key_pressed(Key::ArrowUp),
                i.key_pressed(Key::ArrowDown),
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
                i.key_pressed(Key::Enter),
                i.key_pressed(Key::Home),
                i.key_pressed(Key::End),
            )
        });
        if !(up || down || left || right || enter || home || end) || self.tree_rows.is_empty() {
            return;
        }
        let index = self
            .selected
            .and_then(|s| self.tree_rows.iter().position(|(id, _)| *id == s));
        let last = self.tree_rows.len() - 1;
        let go = |app: &mut App, i: usize| {
            let id = app.tree_rows[i.min(last)].0;
            app.selected = Some(id);
            app.scroll_to = Some(id);
        };
        match index {
            None => go(self, 0),
            Some(i) => {
                let (id, _) = self.tree_rows[i];
                let n = tree.node(id);
                if home {
                    go(self, 0);
                } else if end {
                    go(self, last);
                } else if up {
                    go(self, i.saturating_sub(1));
                } else if down {
                    go(self, i + 1);
                } else if right && n.is_dir() {
                    if self.expanded.insert(id) {
                        self.tree_rows_dirty = true;
                    } else if n.first_child != NONE {
                        go(self, i + 1);
                    }
                } else if left {
                    if n.is_dir() && self.expanded.remove(&id) {
                        self.tree_rows_dirty = true;
                    } else if n.parent != ROOT && n.parent != NONE {
                        self.selected = Some(n.parent);
                        self.scroll_to = Some(n.parent);
                    }
                } else if enter {
                    self.actions.push(Action::Reveal(id));
                }
            }
        }
    }

    /// Starts an export of the current scope (asks where to save first).
    pub(super) fn export_dialog(&mut self, ctx: &egui::Context, tree: &Tree) {
        if self.demo {
            self.toast("Demo mode: nothing is written to this PC.", false);
            return;
        }
        let scope = self.scope;
        let name = if scope == ROOT {
            "spaceforge-report".to_string()
        } else {
            let n: String = tree
                .name(scope)
                .chars()
                .map(|c| if c.is_alphanumeric() { c } else { '-' })
                .collect();
            format!("spaceforge-{}", n.trim_matches('-'))
        };
        let (tx, c, shared, utc_offset) = (
            self.tx.clone(),
            ctx.clone(),
            self.tree.clone(),
            self.utc_offset,
        );
        std::thread::spawn(move || {
            let Some(path) = rfd::FileDialog::new()
                .set_title("Export this view")
                .set_file_name(format!("{name}.csv"))
                .add_filter("CSV table", &["csv"])
                .add_filter("HTML report", &["html"])
                .add_filter("JSON", &["json"])
                .save_file()
            else {
                return;
            };
            let format = Format::from_path(&path).unwrap_or(Format::Csv);
            let opts = ExportOptions {
                format,
                // A web page with millions of rows helps nobody.
                max_depth: (format == Format::Html).then_some(3),
                include_files: format != Format::Html,
                utc_offset,
                ..Default::default()
            };
            let t = shared.read().unwrap_or_else(|e| e.into_inner());
            let result = export::export(&t, scope, &path, &opts).map(|rows| (path, rows));
            drop(t);
            let _ = tx.send(Msg::Exported(result));
            c.request_repaint();
        });
    }

    /// The treemap root for the current scope: with a single scan the map of
    /// "everything" is the map of that scan.
    fn map_root(&self, tree: &Tree) -> NodeId {
        if self.scope == ROOT {
            let roots = tree.roots();
            if roots.len() == 1 {
                return roots[0];
            }
        }
        self.scope
    }

    fn map_free_space(&self, tree: &Tree, root: NodeId) -> u64 {
        if !self.settings.treemap_free_space || root == ROOT {
            return 0;
        }
        let n = tree.node(root);
        if !n.has(flags::ROOT) || !is_drive_root(tree.name(root)) {
            return 0;
        }
        self.drives
            .iter()
            .find(|d| d.root.eq_ignore_ascii_case(tree.name(root)))
            .map(|d| d.free)
            .unwrap_or(0)
    }

    pub(super) fn tree_ui(&mut self, ui: &mut Ui, tree: &Tree) {
        let p = pal(ui);
        let scope_node = *tree.node(self.scope);
        let subtitle = format!(
            "{} · {} on disk · {} files · {} folders",
            fmt_size(scope_node.size),
            fmt_size(scope_node.alloc),
            fmt_count(scope_node.files as u64),
            fmt_count(scope_node.dirs as u64)
        );
        let (mut do_export, mut do_snapshot, mut toggle_pane) = (false, false, false);
        let pane = self.settings.treemap_pane;
        Self::page_header(ui, "Folders", &subtitle, |ui| {
            if widgets::ghost_button(ui, &Icon::EXPORT.with("Export")).clicked() {
                do_export = true;
            }
            if widgets::ghost_button(ui, &Icon::SAVE.with("Save snapshot")).clicked() {
                do_snapshot = true;
            }
            if widgets::ghost_button(
                ui,
                &Icon::TREEMAP.with(if pane { "Hide treemap" } else { "Show treemap" }),
            )
            .clicked()
            {
                toggle_pane = true;
            }
        });
        if do_export {
            self.export_dialog(ui.ctx(), tree);
        }
        if do_snapshot {
            self.save_snapshot(ui.ctx());
        }
        if toggle_pane {
            self.settings.treemap_pane = !pane;
            let _ = self.settings.save(&self.app_dir);
        }
        self.scope_bar(ui, tree);

        self.tree_keys(ui, tree);
        if self.tree_rows_dirty {
            self.rebuild_tree_rows(tree);
        }

        let total_h = ui.available_height();
        let map_h = if self.settings.treemap_pane {
            (total_h * 0.36).clamp(120.0, 320.0)
        } else {
            0.0
        };
        let table_h = total_h - map_h - if map_h > 0.0 { 8.0 } else { 0.0 };

        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), table_h),
            Layout::top_down(Align::Min),
            |ui| {
                widgets::table_card(ui, |ui| self.tree_table(ui, tree));
            },
        );
        if map_h > 0.0 {
            ui.add_space(4.0);
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), map_h),
                Layout::top_down(Align::Min),
                |ui| {
                    egui::Frame::new()
                        .fill(p.card)
                        .stroke(Stroke::new(1.0_f32, p.border))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(egui::Margin::same(6))
                        .show(ui, |ui| {
                            ui.set_height(ui.available_height());
                            let root = self.map_root(tree);
                            let params = TreemapParams {
                                root,
                                selected: self.selected,
                                by_alloc: self.settings.by_alloc,
                                free_space: self.map_free_space(tree, root),
                                highlight_ext: None,
                                highlight_category: None,
                                utc_offset: self.utc_offset,
                            };
                            let mut view = std::mem::take(&mut self.pane_map);
                            let (resp, out) = view.show(ui, tree, &params);
                            self.pane_map = view;
                            if let Some(id) = out.clicked {
                                self.show_in_tree(id);
                            }
                            if let Some(id) = out.double_clicked {
                                let target = if tree.node(id).is_dir() {
                                    id
                                } else {
                                    tree.node(id).parent
                                };
                                self.actions.push(Action::Focus(target));
                            }
                            if let Some(id) = out.context {
                                self.context_node = Some(id);
                            }
                            if let Some(id) = self.context_node {
                                resp.context_menu(|ui| self.node_menu(ui, tree, id));
                            }
                        });
                },
            );
        }
    }

    fn tree_table(&mut self, ui: &mut Ui, tree: &Tree) {
        let p = pal(ui);
        let width = ui.available_width();
        let cols = Columns::for_width(width);
        let by_alloc = self.settings.by_alloc;

        // Header
        let (hrect, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
        ui.painter().hline(
            hrect.x_range().shrink(6.0),
            hrect.bottom() - 1.0,
            Stroke::new(1.0_f32, p.border),
        );
        let mut x = hrect.left() + 12.0;
        let heads: [(TreeCol, &str, f32, bool); 7] = [
            (TreeCol::Name, "NAME", cols.name, false),
            (TreeCol::Percent, "SHARE OF PARENT", cols.percent, false),
            (TreeCol::Size, "SIZE", cols.size, true),
            (TreeCol::Alloc, "ON DISK", cols.alloc, true),
            (TreeCol::Files, "FILES", cols.files, true),
            (TreeCol::Dirs, "FOLDERS", cols.dirs, true),
            (TreeCol::Modified, "MODIFIED", cols.modified, true),
        ];
        for (col, text, w, right) in heads {
            if w <= 0.0 {
                continue;
            }
            let r = Rect::from_min_max(pos2(x, hrect.top()), pos2(x + w - 12.0, hrect.bottom()));
            let sorted = (self.tree_sort.0 == col).then_some(self.tree_sort.1);
            if widgets::column_header(ui, r, text, sorted, right, ("tree-col", text)) {
                self.tree_sort = if self.tree_sort.0 == col {
                    (col, !self.tree_sort.1)
                } else {
                    (col, col == TreeCol::Name)
                };
                self.tree_rows_dirty = true;
            }
            x += w;
        }

        ui.spacing_mut().item_spacing.y = 0.0;
        let view_h = ui.available_height();
        let mut area = egui::ScrollArea::vertical()
            .id_salt("tree-rows")
            .auto_shrink([false, false]);
        if let Some(target) = self.scroll_to.take() {
            if let Some(i) = self.tree_rows.iter().position(|(id, _)| *id == target) {
                let (top, bottom) = (i as f32 * ROW_H, (i + 1) as f32 * ROW_H);
                let cur = self.tree_scroll;
                if top < cur {
                    area = area.vertical_scroll_offset((top - ROW_H * 2.0).max(0.0));
                } else if bottom > cur + view_h {
                    area = area.vertical_scroll_offset(bottom - view_h + ROW_H * 2.0);
                }
            }
        }
        let mut toggle: Option<NodeId> = None;
        let mut select: Option<NodeId> = None;
        let total = self.tree_rows.len();
        let out = area.show_rows(ui, ROW_H, total, |ui, range| {
            let rows: Vec<(NodeId, u16)> = self.tree_rows[range].to_vec();
            for (id, depth) in rows {
                let n = *tree.node(id);
                let (rect, resp) = ui.allocate_exact_size(vec2(width, ROW_H), Sense::click());
                let selected = self.selected == Some(id);
                if selected {
                    ui.painter().rect_filled(
                        rect.shrink2(vec2(0.0, 1.0)),
                        CornerRadius::same(7),
                        p.selected,
                    );
                } else if resp.hovered() {
                    ui.painter().rect_filled(
                        rect.shrink2(vec2(0.0, 1.0)),
                        CornerRadius::same(7),
                        p.hover,
                    );
                }
                let cy = rect.center().y;
                let mut x = rect.left() + 12.0;

                // Name: indent, chevron, icon, text, badges.
                let indent = (depth as f32 * 18.0).min(cols.name - 120.0).max(0.0);
                let chevron = Rect::from_center_size(pos2(x + indent + 8.0, cy), vec2(20.0, ROW_H));
                let has_kids = n.is_dir() && n.first_child != NONE;
                let open = self.expanded.contains(&id) || (depth == 0 && self.scope != ROOT);
                if has_kids {
                    let glyph = if open {
                        Icon::CHEVRON_DOWN
                    } else {
                        Icon::CHEVRON_RIGHT
                    };
                    ui.painter().text(
                        chevron.center(),
                        Align2::CENTER_CENTER,
                        glyph.glyph(),
                        regular(10.0),
                        p.muted,
                    );
                }
                paint_node_icon(ui, pos2(x + indent + 30.0, cy), tree, id);
                let name_left = x + indent + 44.0;
                let name_right = x + cols.name - 12.0;
                let dim = n.has(flags::HARDLINK) || n.has(flags::REPARSE) || n.has(flags::DENIED);
                let font = if n.is_dir() {
                    semibold(13.5)
                } else {
                    regular(13.5)
                };
                let galley = widgets::elided(
                    ui,
                    tree.name(id),
                    font,
                    if dim { p.muted } else { p.text },
                    (name_right - name_left).max(20.0),
                );
                let name_w = galley.size().x;
                let cut = galley.elided;
                ui.painter()
                    .galley(pos2(name_left, cy - galley.size().y / 2.0), galley, p.text);
                let mut bx = name_left + name_w + 8.0;
                for (text, color) in flag_badges(&p, &n) {
                    if bx + 70.0 > name_right {
                        break;
                    }
                    let r =
                        Rect::from_min_max(pos2(bx, rect.top()), pos2(name_right, rect.bottom()));
                    bx += widgets::paint_badge(ui, r, text, color) + 4.0;
                }
                x += cols.name;

                // Share of parent.
                let parent = if depth == 0 || n.parent == NONE {
                    None
                } else {
                    Some(tree.node(n.parent))
                };
                let (part, whole) = match parent {
                    Some(pn) if by_alloc => (n.alloc, pn.alloc),
                    Some(pn) => (n.size, pn.size),
                    None => (1, 1),
                };
                let pct = percent(part, whole);
                let bar = Rect::from_min_size(pos2(x, cy - 4.0), vec2(cols.percent - 74.0, 8.0));
                let fill = if n.is_dir() {
                    p.accent
                } else {
                    node_color(tree, id)
                };
                widgets::paint_bar(ui, bar, pct / 100.0, p.hover, fill);
                widgets::text_in_right(
                    ui,
                    Rect::from_min_max(
                        pos2(bar.right() + 4.0, rect.top()),
                        pos2(x + cols.percent - 14.0, rect.bottom()),
                    ),
                    &fmt_percent(pct),
                    regular(12.5),
                    p.muted,
                );
                x += cols.percent;

                let mut cell = |w: f32, text: String, strong: bool| {
                    if w > 0.0 {
                        let r = Rect::from_min_max(
                            pos2(x, rect.top()),
                            pos2(x + w - 12.0, rect.bottom()),
                        );
                        widgets::text_in_right(
                            ui,
                            r,
                            &text,
                            if strong {
                                semibold(13.0)
                            } else {
                                regular(13.0)
                            },
                            if strong { p.text } else { p.muted },
                        );
                        x += w;
                    }
                };
                cell(cols.size, fmt_size(n.size), !by_alloc);
                cell(cols.alloc, fmt_size(n.alloc), by_alloc);
                cell(
                    cols.files,
                    if n.is_dir() {
                        fmt_count(n.files as u64)
                    } else {
                        String::new()
                    },
                    false,
                );
                cell(
                    cols.dirs,
                    if n.is_dir() {
                        fmt_count(n.dirs as u64)
                    } else {
                        String::new()
                    },
                    false,
                );
                cell(cols.modified, fmt_date(n.mtime, self.utc_offset), false);

                // Interaction
                if resp.clicked() {
                    let on_chevron = resp
                        .interact_pointer_pos()
                        .map(|pos| chevron.contains(pos))
                        .unwrap_or(false);
                    if on_chevron && has_kids {
                        toggle = Some(id);
                    } else {
                        select = Some(id);
                    }
                }
                if resp.double_clicked() && has_kids {
                    toggle = Some(id);
                }
                if resp.secondary_clicked() {
                    select = Some(id);
                }
                let resp = if cut {
                    resp.on_hover_text(tree.name(id))
                } else {
                    resp
                };
                resp.context_menu(|ui| self.node_menu(ui, tree, id));
            }
        });
        self.tree_scroll = out.state.offset.y;
        if let Some(id) = toggle {
            if !self.expanded.remove(&id) {
                self.expanded.insert(id);
            }
            self.selected = Some(id);
            self.tree_rows_dirty = true;
        }
        if let Some(id) = select {
            self.selected = Some(id);
        }
    }

    pub(super) fn treemap_ui(&mut self, ui: &mut Ui, tree: &Tree) {
        let p = pal(ui);
        let root = self.map_root(tree);
        let rn = *tree.node(root);
        let subtitle = format!(
            "{} · {} files. Each block is a file; its area is its size and its colour its type.",
            fmt_size(if self.settings.by_alloc {
                rn.alloc
            } else {
                rn.size
            }),
            fmt_count(rn.files as u64)
        );
        let mut toggle_free = false;
        let free_on = self.settings.treemap_free_space;
        Self::page_header(ui, "Treemap", &subtitle, |ui| {
            let mut v = free_on;
            if widgets::checkbox(ui, &mut v, "Show free space").changed() {
                toggle_free = true;
            }
        });
        if toggle_free {
            self.settings.treemap_free_space = !free_on;
            let _ = self.settings.save(&self.app_dir);
        }
        self.scope_bar(ui, tree);

        let report = self.ensure_report(ui.ctx(), tree.generation());
        let legend_h = 34.0;
        let status_h = 24.0;
        let map_h = (ui.available_height() - legend_h - status_h - 14.0).max(120.0);
        let mut hovered = None;
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), map_h),
            Layout::top_down(Align::Min),
            |ui| {
                egui::Frame::new()
                    .fill(p.card)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::same(6))
                    .show(ui, |ui| {
                        ui.set_height(ui.available_height());
                        let params = TreemapParams {
                            root,
                            selected: self.selected,
                            by_alloc: self.settings.by_alloc,
                            free_space: self.map_free_space(tree, root),
                            highlight_ext: None,
                            highlight_category: self.map_highlight,
                            utc_offset: self.utc_offset,
                        };
                        let mut view = std::mem::take(&mut self.full_map);
                        let (resp, out) = view.show(ui, tree, &params);
                        self.full_map = view;
                        hovered = out.hovered;
                        if let Some(id) = out.clicked {
                            self.selected = Some(id);
                        }
                        if let Some(id) = out.double_clicked {
                            let target = if tree.node(id).is_dir() {
                                id
                            } else {
                                tree.node(id).parent
                            };
                            self.actions.push(Action::Focus(target));
                        }
                        if out.zoom_out && self.scope != ROOT {
                            self.actions
                                .push(Action::Focus(tree.node(self.scope).parent));
                        }
                        if let Some(id) = out.context {
                            self.context_node = Some(id);
                            self.selected = Some(id);
                        }
                        if let Some(id) = self.context_node {
                            resp.context_menu(|ui| self.node_menu(ui, tree, id));
                        }
                    });
            },
        );
        ui.add_space(4.0);
        // Status line: what is under the pointer, or what is selected.
        let shown = hovered.or(self.selected).filter(|&id| tree.is_live(id));
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), status_h),
            Layout::left_to_right(Align::Center),
            |ui| match shown {
                Some(id) => {
                    let n = tree.node(id);
                    ui.label(RichText::new(fmt_size(n.size)).font(semibold(13.0)));
                    ui.add(
                        egui::Label::new(RichText::new(tree.path(id)).size(13.0).color(p.muted))
                            .truncate(),
                    );
                }
                None => {
                    ui.label(
                        RichText::new(
                            "Click a block to select it, double-click to zoom in, Backspace to go up, right-click for actions.",
                        )
                        .size(12.5)
                        .color(p.faint),
                    );
                }
            },
        );
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), legend_h),
            Layout::left_to_right(Align::Center),
            |ui| {
                if let Some((report, _)) = &report {
                    if let Some(cat) =
                        treemap_view::legend(ui, tree, &report.cats, self.map_highlight)
                    {
                        self.map_highlight = if self.map_highlight == Some(cat) {
                            None
                        } else {
                            Some(cat)
                        };
                    }
                }
            },
        );
    }
}
