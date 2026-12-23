//! The File types, Largest, Age and size, and Search tabs.

use super::app::{Action, App, Msg, Report, Tab};
use super::charts::{self, Slice};
use super::cleanup_view::items_text;
use super::theme::{pal, regular, semibold, Icon};
use super::tree_view::{flag_badges, paint_node_icon};
use super::widgets;
use crate::analysis::{self, Filter, SearchResult, SortBy};
use crate::filetypes::{ext_rgb, Category};
use crate::tree::{NodeId, Tree, ROOT};
use crate::util::{fmt_age, fmt_count, fmt_date, fmt_percent, fmt_size, percent};
use eframe::egui::{
    self, pos2, vec2, Align, Color32, CornerRadius, Frame, Layout, Margin, Rect, RichText, Sense,
    Stroke, Ui,
};
use std::collections::HashSet;
use std::sync::Arc;

const ROW_H: f32 = 44.0;
/// The part of a row that ticks it.
const TICK_W: f32 = 46.0;
const DAY: i64 = 86_400;

const SIZE_CHOICES: [(&str, Option<u64>, Option<u64>); 7] = [
    ("Any size", None, None),
    ("Over 1 MB", Some(1 << 20), None),
    ("Over 100 MB", Some(100 << 20), None),
    ("Over 1 GB", Some(1 << 30), None),
    ("Over 10 GB", Some(10 << 30), None),
    ("Under 16 KB", None, Some((16 << 10) - 1)),
    ("Empty", None, Some(0)),
];

/// (label, modified within the last N days, modified more than N days ago)
const AGE_CHOICES: [(&str, Option<i64>, Option<i64>); 7] = [
    ("Any date", None, None),
    ("Last 7 days", Some(7), None),
    ("Last 30 days", Some(30), None),
    ("Older than 6 months", None, Some(183)),
    ("Older than 1 year", None, Some(365)),
    ("Older than 2 years", None, Some(730)),
    ("Older than 5 years", None, Some(1826)),
];

const SORT_CHOICES: [(&str, SortBy); 5] = [
    ("Largest first", SortBy::SizeDesc),
    ("Smallest first", SortBy::SizeAsc),
    ("Oldest first", SortBy::Oldest),
    ("Newest first", SortBy::Newest),
    ("Name", SortBy::Name),
];

/// The filters of the Search tab and its latest result.
pub struct SearchState {
    pub text: String,
    pub folders: bool,
    pub category: Option<Category>,
    /// Extension typed by the user, without the dot.
    pub ext: String,
    pub size_ix: usize,
    pub age_ix: usize,
    pub owner: Option<String>,
    pub sort_ix: usize,
    /// The filters changed since the last search was started.
    pub dirty: bool,
    seq: u64,
    pending: Option<u64>,
    pub result: Option<Arc<SearchResult>>,
}

impl Default for SearchState {
    fn default() -> Self {
        SearchState {
            text: String::new(),
            folders: false,
            category: None,
            ext: String::new(),
            size_ix: 0,
            age_ix: 0,
            owner: None,
            sort_ix: 0,
            dirty: true,
            seq: 0,
            pending: None,
            result: None,
        }
    }
}

impl SearchState {
    pub fn receive(&mut self, seq: u64, result: Arc<SearchResult>) {
        if self.pending == Some(seq) {
            self.pending = None;
            self.result = Some(result);
        }
    }

    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    /// A filled-in search for the screenshot.
    pub fn demo_fill(&mut self) {
        self.category = Some(Category::Video);
        self.size_ix = 3;
        self.age_ix = 4;
        self.dirty = true;
    }

    fn filter(&self, tree: &Tree, by_alloc: bool, now: i64) -> Option<Filter> {
        let (_, min_size, max_size) = SIZE_CHOICES[self.size_ix];
        let (_, within, older) = AGE_CHOICES[self.age_ix];
        let ext = self
            .ext
            .trim()
            .trim_start_matches(['*', '.'])
            .to_lowercase();
        let ext_id = if ext.is_empty() {
            None
        } else {
            // An extension no file has matches nothing at all.
            Some(tree.ext_id(&ext)?)
        };
        let owner = match &self.owner {
            None => None,
            Some(name) => Some(
                (1..tree.owner_count() as u16).find(|&i| tree.owner_name(i) == name.as_str())?,
            ),
        };
        Some(Filter {
            text: self.text.trim().to_string(),
            ext: ext_id,
            category: self.category,
            owner,
            min_size,
            max_size,
            modified_before: older.map(|d| now - d * DAY),
            modified_after: within.map(|d| now - d * DAY),
            folders: self.folders,
            by_alloc,
        })
    }

    fn is_default(&self) -> bool {
        self.text.trim().is_empty()
            && self.category.is_none()
            && self.ext.trim().is_empty()
            && self.size_ix == 0
            && self.age_ix == 0
            && self.owner.is_none()
            && !self.folders
    }
}

fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

/// A click on `id` in the list `ids`: `toggle` adds or takes away one entry,
/// `range` adds everything from `anchor` on, a plain click starts over.
fn mark(
    marked: &mut HashSet<NodeId>,
    ids: &[NodeId],
    anchor: Option<NodeId>,
    id: NodeId,
    toggle: bool,
    range: bool,
) {
    let place = |want: NodeId| ids.iter().position(|&i| i == want);
    if range {
        let Some(to) = place(id) else { return };
        let from = anchor.and_then(place).unwrap_or(to);
        if !toggle {
            marked.clear();
        }
        marked.extend(&ids[from.min(to)..=from.max(to)]);
    } else if toggle {
        // Ctrl+click after a plain click: both are meant.
        if let Some(first) = anchor.filter(|&a| marked.is_empty() && a != id) {
            marked.extend(place(first).map(|_| first));
        }
        if !marked.remove(&id) {
            marked.insert(id);
        }
    } else {
        marked.clear();
    }
}

fn stale_spinner(ui: &mut Ui, fresh: bool) {
    if !fresh {
        let p = pal(ui);
        ui.add(egui::Spinner::new().size(16.0).color(p.accent));
    }
}

impl App {
    /// A list of files or folders: name and location, sizes, date, type.
    /// Several can be selected (tick, Ctrl+click, Shift+click) and moved to
    /// the Recycle Bin together.
    pub(super) fn node_table(&mut self, ui: &mut Ui, tree: &Tree, ids: &[NodeId], salt: &str) {
        let p = pal(ui);
        if !self.marked.is_empty() {
            // What this list does not show must not go along unseen.
            let shown: HashSet<NodeId> = ids.iter().copied().collect();
            self.marked
                .retain(|id| shown.contains(id) && tree.is_live(*id));
        }
        if !self.marked.is_empty() {
            self.marked_bar(ui, tree);
        }
        let width = ui.available_width();
        let (hrect, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
        ui.painter().hline(
            hrect.x_range().shrink(6.0),
            hrect.bottom() - 1.0,
            Stroke::new(1.0_f32, p.border),
        );
        let (w_size, w_alloc, w_date, w_kind) = (92.0, 92.0, 150.0, 124.0);
        let name_x = hrect.left() + 84.0;
        let name_w = (width - 84.0 - w_size - w_alloc - w_date - w_kind - 12.0).max(140.0);
        let head = |x: f32, w: f32, text: &str, right: bool| {
            let r = Rect::from_min_max(pos2(x, hrect.top()), pos2(x + w - 12.0, hrect.bottom()));
            if right {
                widgets::text_in_right(ui, r, text, semibold(12.0), p.faint);
            } else {
                widgets::text_in(ui, r, text, semibold(12.0), p.faint);
            }
        };
        head(hrect.left() + 14.0, 40.0, "#", false);
        head(name_x, name_w, "NAME AND LOCATION", false);
        let mut x = name_x + name_w;
        head(x, w_size, "SIZE", true);
        x += w_size;
        head(x, w_alloc, "ON DISK", true);
        x += w_alloc;
        head(x, w_date, "MODIFIED", true);
        x += w_date;
        head(x + 12.0, w_kind, "TYPE", false);

        ui.spacing_mut().item_spacing.y = 0.0;
        let by_alloc = self.settings.by_alloc;
        let mut select = None;
        let mut click = None;
        let mut reveal = None;
        egui::ScrollArea::vertical()
            .id_salt(salt)
            .auto_shrink([false, false])
            .show_rows(ui, ROW_H, ids.len(), |ui, range| {
                for i in range {
                    let id = ids[i];
                    let (rect, resp) = ui.allocate_exact_size(vec2(width, ROW_H), Sense::click());
                    if !tree.is_live(id) {
                        continue;
                    }
                    let n = *tree.node(id);
                    let marked = self.marked.contains(&id);
                    if self.selected == Some(id) || marked {
                        ui.painter().rect_filled(
                            rect.shrink2(vec2(0.0, 1.0)),
                            CornerRadius::same(8),
                            p.selected,
                        );
                    } else if resp.hovered() {
                        ui.painter().rect_filled(
                            rect.shrink2(vec2(0.0, 1.0)),
                            CornerRadius::same(8),
                            p.hover,
                        );
                    }
                    let cy = rect.center().y;
                    let tick = Rect::from_min_size(rect.min, vec2(TICK_W, ROW_H));
                    let on_tick = resp.hover_pos().is_some_and(|q| tick.contains(q));
                    if marked || resp.hovered() {
                        let r =
                            Rect::from_center_size(pos2(rect.left() + 23.0, cy), vec2(18.0, 18.0));
                        widgets::paint_checkbox(ui, r, Some(marked), on_tick);
                    } else {
                        widgets::text_in(
                            ui,
                            Rect::from_min_size(
                                pos2(rect.left() + 14.0, rect.top()),
                                vec2(40.0, ROW_H),
                            ),
                            &(i + 1).to_string(),
                            regular(12.5),
                            p.faint,
                        );
                    }
                    paint_node_icon(ui, pos2(rect.left() + 64.0, cy), tree, id);
                    // Name on top, the folder it is in below.
                    let top = Rect::from_min_size(
                        pos2(name_x, rect.top() + 5.0),
                        vec2(name_w - 14.0, 19.0),
                    );
                    let (gw, _) = widgets::name_in(
                        ui,
                        Rect::from_min_size(top.min, vec2(top.width() - 90.0, top.height())),
                        tree.name(id),
                        semibold(13.5),
                        p.text,
                    );
                    let mut bx = top.left() + gw + 8.0;
                    for (text, color) in flag_badges(&p, &n).into_iter().take(1) {
                        let r = Rect::from_min_max(pos2(bx, top.top()), top.max);
                        bx += widgets::paint_badge(ui, r, text, color) + 4.0;
                    }
                    let parent = if n.parent == ROOT {
                        String::new()
                    } else {
                        tree.path(n.parent)
                    };
                    widgets::text_in(
                        ui,
                        Rect::from_min_size(
                            pos2(name_x, rect.top() + 23.0),
                            vec2(name_w - 14.0, 17.0),
                        ),
                        &parent,
                        regular(12.0),
                        p.muted,
                    );
                    let mut x = name_x + name_w;
                    let mut cell = |w: f32, text: &str, strong: bool| {
                        let r = Rect::from_min_max(
                            pos2(x, rect.top()),
                            pos2(x + w - 12.0, rect.bottom()),
                        );
                        widgets::text_in_right(
                            ui,
                            r,
                            text,
                            if strong {
                                semibold(13.5)
                            } else {
                                regular(13.0)
                            },
                            if strong { p.text } else { p.muted },
                        );
                        x += w;
                    };
                    cell(w_size, &fmt_size(n.size), !by_alloc);
                    cell(w_alloc, &fmt_size(n.alloc), by_alloc);
                    let date = fmt_date(n.mtime, self.utc_offset);
                    let when = if date.is_empty() {
                        String::new()
                    } else {
                        format!("{date} · {}", fmt_age(n.mtime, self.now))
                    };
                    cell(w_date, &when, false);
                    let kind_rect =
                        Rect::from_min_size(pos2(x + 12.0, rect.top()), vec2(w_kind - 16.0, ROW_H));
                    if n.is_dir() {
                        widgets::text_in(
                            ui,
                            kind_rect,
                            &format!("{} files", fmt_count(n.files as u64)),
                            regular(12.5),
                            p.muted,
                        );
                    } else {
                        let cat = tree.ext_category(n.ext);
                        let ext = tree.ext_name(n.ext);
                        let label = if ext.is_empty() {
                            cat.label().to_string()
                        } else {
                            format!(".{ext}")
                        };
                        let color = rgb(ext_rgb(ext, cat));
                        // Slightly brighter text on dark, darker on light, for contrast.
                        let fg = if p.dark {
                            color.lerp_to_gamma(Color32::WHITE, 0.25)
                        } else {
                            color.lerp_to_gamma(Color32::BLACK, 0.35)
                        };
                        widgets::paint_badge(ui, kind_rect, &label, fg);
                    }
                    if resp.clicked() {
                        let keys = ui.input(|i| i.modifiers);
                        let at = resp.interact_pointer_pos();
                        let on_tick = at.is_some_and(|q| tick.contains(q));
                        click = Some((id, keys.command || on_tick, keys.shift));
                    }
                    if resp.secondary_clicked() {
                        select = Some(id);
                    }
                    if resp.double_clicked() && !on_tick {
                        reveal = Some(id);
                    }
                    resp.context_menu(|ui| self.node_menu(ui, tree, id));
                }
            });
        if let Some((id, toggle, range)) = click {
            mark(&mut self.marked, ids, self.selected, id, toggle, range);
            // The start of a range stays where it is.
            if !range || self.selected.is_none() {
                self.selected = Some(id);
            }
        }
        if let Some(id) = select {
            if !self.marked.contains(&id) {
                self.marked.clear();
            }
            self.selected = Some(id);
        }
        if let Some(id) = reveal {
            self.actions.push(Action::ShowInTree(id));
        }
    }

    /// How much is selected in the list, and what can be done with it.
    fn marked_bar(&mut self, ui: &mut Ui, tree: &Tree) {
        let p = pal(ui);
        let by_alloc = self.settings.by_alloc;
        let size: u64 = self
            .marked
            .iter()
            .map(|&id| tree.node(id))
            .map(|n| if by_alloc { n.alloc } else { n.size })
            .sum();
        let count = self.marked.len() as u64;
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 40.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.add_space(14.0);
                let text = format!("{} selected · {}", items_text(count), fmt_size(size));
                ui.label(RichText::new(text).font(semibold(14.0)));
                ui.label(
                    RichText::new("Shift+click selects a range")
                        .size(12.5)
                        .color(p.faint),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let label = Icon::DELETE.with("Move to Recycle Bin");
                    if widgets::danger_button(ui, &label, !self.cleanup.busy).clicked() {
                        self.actions.push(Action::DeleteMarked);
                    }
                    if widgets::ghost_button(ui, "Clear selection").clicked() {
                        self.marked.clear();
                    }
                    if self.cleanup.busy {
                        ui.add(egui::Spinner::new().size(16.0).color(p.accent));
                    }
                });
            },
        );
    }

    /// The "Export list" button of a page header.
    fn export_button(ui: &mut Ui, shown: usize) -> bool {
        widgets::ghost_button_enabled(ui, &Icon::EXPORT.with("Export list"), shown > 0)
            .on_hover_text(format!(
                "Save the {} shown here as a CSV table",
                items_text(shown as u64)
            ))
            .clicked()
    }

    /// Asks for a file name and writes the shown entries as CSV.
    fn export_list(&mut self, ctx: &egui::Context, ids: Vec<NodeId>, name: &'static str) {
        if self.demo {
            self.toast("Demo mode: nothing is written to this PC.", false);
            return;
        }
        let (tx, c, shared, utc_offset, generation) = (
            self.tx.clone(),
            ctx.clone(),
            self.tree.clone(),
            self.utc_offset,
            self.seen_generation,
        );
        std::thread::spawn(move || {
            let Some(path) = rfd::FileDialog::new()
                .set_title("Export the list")
                .set_file_name(name)
                .add_filter("CSV table", &["csv"])
                .save_file()
            else {
                return;
            };
            let t = shared.read().unwrap_or_else(|e| e.into_inner());
            let result = if t.generation() == generation {
                crate::export::export_list_csv(&t, &ids, utc_offset, &path).map(|n| (path, n))
            } else {
                Err("The scan changed while the file was chosen. Export the list again.".into())
            };
            drop(t);
            let _ = tx.send(Msg::Exported(result));
            c.request_repaint();
        });
    }

    fn report_or_busy(&mut self, ui: &mut Ui, tree: &Tree) -> Option<(Arc<Report>, bool)> {
        let r = self.ensure_report(ui.ctx(), tree.generation());
        if r.is_none() {
            widgets::busy_state(ui, "Analyzing", "Adding up file types, sizes and ages.");
        }
        r
    }

    // ----------------------------------------------------------------------------------
    // File types
    // ----------------------------------------------------------------------------------

    pub(super) fn types_ui(&mut self, ui: &mut Ui, tree: &Tree) {
        let p = pal(ui);
        let scope = *tree.node(self.scope);
        let by_alloc = self.settings.by_alloc;
        let whole = if by_alloc { scope.alloc } else { scope.size };
        let report = self.ensure_report(ui.ctx(), tree.generation());
        let kinds = report.as_ref().map(|(r, _)| r.exts.len()).unwrap_or(0);
        let fresh = report.as_ref().map(|(_, f)| *f).unwrap_or(false);
        Self::page_header(
            ui,
            "File types",
            &format!(
                "{} in {} files · {} different types",
                fmt_size(whole),
                fmt_count(scope.files as u64),
                fmt_count(kinds as u64)
            ),
            |ui| stale_spinner(ui, fresh),
        );
        self.scope_bar(ui, tree);
        let Some((report, _)) = report else {
            widgets::busy_state(ui, "Analyzing", "Adding up file types, sizes and ages.");
            return;
        };

        let h = ui.available_height();
        let mut pick_ext: Option<String> = None;
        let mut pick_cat: Option<Category> = None;
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), h),
            Layout::left_to_right(Align::Min),
            |ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                // Left: categories.
                ui.allocate_ui_with_layout(vec2(312.0, h), Layout::top_down(Align::Min), |ui| {
                    Frame::new()
                        .fill(p.card)
                        .stroke(Stroke::new(1.0_f32, p.border))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::same(16))
                        .show(ui, |ui| {
                            ui.set_width(280.0);
                            ui.set_height((h - 34.0).max(60.0));
                            let slices: Vec<Slice> = report
                                .cats
                                .iter()
                                .map(|c| {
                                    let v = if by_alloc { c.alloc } else { c.size };
                                    Slice {
                                        label: c.category.label().to_string(),
                                        value: v as f64,
                                        color: rgb(c.category.rgb()),
                                        detail: format!(
                                            "{} · {} files",
                                            fmt_size(v),
                                            fmt_count(c.files)
                                        ),
                                    }
                                })
                                .collect();
                            ui.vertical_centered(|ui| {
                                charts::donut(
                                    ui,
                                    196.0,
                                    &slices,
                                    &fmt_size(whole),
                                    if by_alloc { "on disk" } else { "in total" },
                                );
                            });
                            ui.add_space(8.0);
                            ui.spacing_mut().item_spacing.y = 0.0;
                            egui::ScrollArea::vertical()
                                .id_salt("cat-legend")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    for c in &report.cats {
                                        let v = if by_alloc { c.alloc } else { c.size };
                                        let (rect, resp) = ui.allocate_exact_size(
                                            vec2(ui.available_width(), 30.0),
                                            Sense::click(),
                                        );
                                        if resp.hovered() {
                                            ui.painter().rect_filled(
                                                rect,
                                                CornerRadius::same(7),
                                                p.hover,
                                            );
                                        }
                                        let dot = Rect::from_center_size(
                                            pos2(rect.left() + 12.0, rect.center().y),
                                            vec2(10.0, 10.0),
                                        );
                                        ui.painter().rect_filled(
                                            dot,
                                            CornerRadius::same(3),
                                            rgb(c.category.rgb()),
                                        );
                                        widgets::text_in(
                                            ui,
                                            Rect::from_min_max(
                                                pos2(rect.left() + 26.0, rect.top()),
                                                pos2(rect.right() - 130.0, rect.bottom()),
                                            ),
                                            c.category.label(),
                                            regular(13.5),
                                            p.text,
                                        );
                                        widgets::text_in_right(
                                            ui,
                                            Rect::from_min_max(
                                                pos2(rect.right() - 130.0, rect.top()),
                                                pos2(rect.right() - 58.0, rect.bottom()),
                                            ),
                                            &fmt_size(v),
                                            semibold(13.0),
                                            p.text,
                                        );
                                        widgets::text_in_right(
                                            ui,
                                            Rect::from_min_max(
                                                pos2(rect.right() - 56.0, rect.top()),
                                                pos2(rect.right() - 6.0, rect.bottom()),
                                            ),
                                            &fmt_percent(percent(v, whole)),
                                            regular(12.5),
                                            p.muted,
                                        );
                                        if resp
                                            .on_hover_text("Search for files of this kind")
                                            .clicked()
                                        {
                                            pick_cat = Some(c.category);
                                        }
                                    }
                                });
                        });
                });
                // Right: extensions.
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), h),
                    Layout::top_down(Align::Min),
                    |ui| {
                        widgets::table_card(ui, |ui| {
                            let width = ui.available_width();
                            let (hrect, _) =
                                ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
                            ui.painter().hline(
                                hrect.x_range().shrink(6.0),
                                hrect.bottom() - 1.0,
                                Stroke::new(1.0_f32, p.border),
                            );
                            let (w_files, w_size, w_share) = (96.0, 96.0, 190.0);
                            let w_kind = if width > 600.0 { 120.0 } else { 0.0 };
                            let w_ext = width - w_files - w_size - w_share - w_kind - 12.0;
                            let col = |x: f32, w: f32| {
                                Rect::from_min_max(
                                    pos2(x, hrect.top()),
                                    pos2(x + w - 12.0, hrect.bottom()),
                                )
                            };
                            let mut x = hrect.left() + 14.0;
                            widgets::text_in(ui, col(x, w_ext), "TYPE", semibold(12.0), p.faint);
                            x += w_ext;
                            if w_kind > 0.0 {
                                widgets::text_in(
                                    ui,
                                    col(x, w_kind),
                                    "KIND",
                                    semibold(12.0),
                                    p.faint,
                                );
                                x += w_kind;
                            }
                            widgets::text_in_right(
                                ui,
                                col(x, w_files),
                                "FILES",
                                semibold(12.0),
                                p.faint,
                            );
                            x += w_files;
                            widgets::text_in_right(
                                ui,
                                col(x, w_size),
                                if by_alloc { "ON DISK" } else { "SIZE" },
                                semibold(12.0),
                                p.faint,
                            );
                            x += w_size;
                            widgets::text_in(ui, col(x, w_share), "SHARE", semibold(12.0), p.faint);

                            ui.spacing_mut().item_spacing.y = 0.0;
                            egui::ScrollArea::vertical()
                                .id_salt("ext-rows")
                                .auto_shrink([false, false])
                                .show_rows(ui, 34.0, report.exts.len(), |ui, range| {
                                    for e in &report.exts[range] {
                                        let (rect, resp) = ui
                                            .allocate_exact_size(vec2(width, 34.0), Sense::click());
                                        if resp.hovered() {
                                            ui.painter().rect_filled(
                                                rect.shrink2(vec2(0.0, 1.0)),
                                                CornerRadius::same(7),
                                                p.hover,
                                            );
                                        }
                                        let name = tree.ext_name(e.ext);
                                        let cat = tree.ext_category(e.ext);
                                        let color = rgb(ext_rgb(name, cat));
                                        let cell = |x: f32, w: f32| {
                                            Rect::from_min_max(
                                                pos2(x, rect.top()),
                                                pos2(x + w - 12.0, rect.bottom()),
                                            )
                                        };
                                        let mut x = rect.left() + 14.0;
                                        let dot = Rect::from_center_size(
                                            pos2(x + 5.0, rect.center().y),
                                            vec2(10.0, 12.0),
                                        );
                                        ui.painter().rect_filled(dot, CornerRadius::same(3), color);
                                        let label = if name.is_empty() {
                                            "(no extension)".to_string()
                                        } else {
                                            format!(".{name}")
                                        };
                                        widgets::text_in(
                                            ui,
                                            Rect::from_min_max(
                                                pos2(x + 20.0, rect.top()),
                                                pos2(x + w_ext - 12.0, rect.bottom()),
                                            ),
                                            &label,
                                            semibold(13.5),
                                            p.text,
                                        );
                                        x += w_ext;
                                        if w_kind > 0.0 {
                                            widgets::text_in(
                                                ui,
                                                cell(x, w_kind),
                                                cat.label(),
                                                regular(13.0),
                                                p.muted,
                                            );
                                            x += w_kind;
                                        }
                                        widgets::text_in_right(
                                            ui,
                                            cell(x, w_files),
                                            &fmt_count(e.files),
                                            regular(13.0),
                                            p.muted,
                                        );
                                        x += w_files;
                                        let v = if by_alloc { e.alloc } else { e.size };
                                        widgets::text_in_right(
                                            ui,
                                            cell(x, w_size),
                                            &fmt_size(v),
                                            semibold(13.0),
                                            p.text,
                                        );
                                        x += w_size;
                                        let pct = percent(v, whole);
                                        let bar = Rect::from_min_size(
                                            pos2(x, rect.center().y - 4.0),
                                            vec2(w_share - 74.0, 8.0),
                                        );
                                        widgets::paint_bar(ui, bar, pct / 100.0, p.hover, color);
                                        widgets::text_in_right(
                                            ui,
                                            Rect::from_min_max(
                                                pos2(bar.right() + 4.0, rect.top()),
                                                pos2(x + w_share - 14.0, rect.bottom()),
                                            ),
                                            &fmt_percent(pct),
                                            regular(12.5),
                                            p.muted,
                                        );
                                        if resp
                                            .on_hover_text("Search for files of this type")
                                            .clicked()
                                            && !name.is_empty()
                                        {
                                            pick_ext = Some(name.to_string());
                                        }
                                    }
                                });
                        });
                    },
                );
            },
        );
        if pick_ext.is_some() || pick_cat.is_some() {
            let text = std::mem::take(&mut self.search.text);
            self.search = SearchState::default();
            self.search.text = text;
            self.search.ext = pick_ext.unwrap_or_default();
            self.search.category = pick_cat;
            self.tab = Tab::Search;
        }
    }

    // ----------------------------------------------------------------------------------
    // Largest
    // ----------------------------------------------------------------------------------

    pub(super) fn largest_ui(&mut self, ui: &mut Ui, tree: &Tree) {
        let n = self.settings.top_n;
        let mut mode = self.largest_mode;
        let report = self.ensure_report(ui.ctx(), tree.generation());
        let fresh = report.as_ref().map(|(_, f)| *f).unwrap_or(false);
        let shown = |mode: usize| {
            report.as_ref().map(|(r, _)| match mode {
                0 => &r.largest_files,
                _ => &r.largest_dirs,
            })
        };
        let mut export = false;
        Self::page_header(
            ui,
            "Largest",
            &format!(
                "The {n} largest {} below the folder in focus.",
                if mode == 0 { "files" } else { "folders" }
            ),
            |ui| {
                export = Self::export_button(ui, shown(mode).map_or(0, |ids| ids.len()));
                if let Some(i) = widgets::segmented(ui, &["Files", "Folders"], mode) {
                    mode = i;
                }
                stale_spinner(ui, fresh);
            },
        );
        if export {
            let ids = shown(self.largest_mode).cloned().unwrap_or_default();
            self.export_list(ui.ctx(), ids, "spaceforge-largest.csv");
        }
        self.largest_mode = mode;
        self.scope_bar(ui, tree);
        let Some((report, _)) = report.or_else(|| self.report_or_busy(ui, tree)) else {
            return;
        };
        widgets::table_card(ui, |ui| {
            let ids = if mode == 0 {
                &report.largest_files
            } else {
                &report.largest_dirs
            };
            self.node_table(ui, tree, ids, "largest");
        });
    }

    // ----------------------------------------------------------------------------------
    // Age and size
    // ----------------------------------------------------------------------------------

    pub(super) fn age_ui(&mut self, ui: &mut Ui, tree: &Tree) {
        let p = pal(ui);
        let mut mode = self.age_mode;
        let report = self.ensure_report(ui.ctx(), tree.generation());
        let fresh = report.as_ref().map(|(_, f)| *f).unwrap_or(false);
        let mut export = None;
        Self::page_header(
            ui,
            "Age and size",
            "How old the files are, how big they are, and which were touched first and last.",
            |ui| {
                let ids = report.as_ref().map(|(r, _)| match mode {
                    0 => &r.oldest,
                    _ => &r.newest,
                });
                if Self::export_button(ui, ids.map_or(0, |ids| ids.len())) {
                    export = ids.cloned();
                }
                stale_spinner(ui, fresh);
            },
        );
        if let Some(ids) = export {
            self.export_list(ui.ctx(), ids, "spaceforge-age.csv");
        }
        self.scope_bar(ui, tree);
        let Some((report, _)) = report.or_else(|| self.report_or_busy(ui, tree)) else {
            return;
        };

        let chart_h = 232.0;
        let gap = 12.0;
        let half = (ui.available_width() - gap) / 2.0;
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), chart_h),
            Layout::left_to_right(Align::Min),
            |ui| {
                ui.spacing_mut().item_spacing.x = gap;
                let chart = |ui: &mut Ui, title: &str, hint: &str, bars: Vec<Slice>| {
                    Frame::new()
                        .fill(p.card)
                        .stroke(Stroke::new(1.0_f32, p.border))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::same(14))
                        .show(ui, |ui| {
                            ui.set_width(half - 30.0);
                            ui.set_height(chart_h - 30.0);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.allocate_ui_with_layout(
                                    vec2(ui.available_width(), 20.0),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.label(RichText::new(title).font(semibold(15.0)));
                                        ui.label(RichText::new(hint).size(12.0).color(p.faint));
                                    },
                                );
                                let size = vec2(ui.available_width(), ui.available_height() - 2.0);
                                charts::histogram(ui, size, &bars, &|i| {
                                    fmt_size(bars[i].value as u64)
                                });
                            });
                        });
                };
                let age_colors = [
                    p.good,
                    p.good.lerp_to_gamma(p.info, 0.5),
                    p.info,
                    p.info.lerp_to_gamma(p.accent, 0.5),
                    p.accent,
                    p.accent.lerp_to_gamma(p.warn, 0.5),
                    p.warn,
                    p.faint,
                ];
                let bars: Vec<Slice> = report
                    .age
                    .iter()
                    .enumerate()
                    .map(|(i, b)| Slice {
                        label: b.label.to_string(),
                        value: b.size as f64,
                        color: age_colors[i.min(age_colors.len() - 1)],
                        detail: format!("{} · {} files", fmt_size(b.size), fmt_count(b.files)),
                    })
                    .collect();
                chart(
                    ui,
                    "By last change",
                    "space taken by files of each age",
                    bars,
                );
                let bars: Vec<Slice> = report
                    .sizes
                    .iter()
                    .map(|b| Slice {
                        label: b.label.to_string(),
                        value: b.size as f64,
                        color: p.accent,
                        detail: format!("{} · {} files", fmt_size(b.size), fmt_count(b.files)),
                    })
                    .collect();
                chart(
                    ui,
                    "By file size",
                    "space taken by files of each size",
                    bars,
                );
            },
        );
        ui.add_space(4.0);
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 36.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                if let Some(i) = widgets::segmented(ui, &["Oldest files", "Newest files"], mode) {
                    mode = i;
                }
                ui.label(
                    RichText::new("by the date they were last changed")
                        .size(12.5)
                        .color(p.faint),
                );
            },
        );
        self.age_mode = mode;
        widgets::table_card(ui, |ui| {
            let ids = if mode == 0 {
                &report.oldest
            } else {
                &report.newest
            };
            self.node_table(ui, tree, ids, "age");
        });
    }

    // ----------------------------------------------------------------------------------
    // Search
    // ----------------------------------------------------------------------------------

    fn start_search(&mut self, ctx: &egui::Context, tree: &Tree) {
        self.search.dirty = false;
        self.search.seq += 1;
        let seq = self.search.seq;
        let Some(filter) = self.search.filter(tree, self.settings.by_alloc, self.now) else {
            self.search.result = Some(Arc::new(SearchResult::default()));
            return;
        };
        self.search.pending = Some(seq);
        let sort = SORT_CHOICES[self.search.sort_ix].1;
        let (tx, c, shared, scope, limit) = (
            self.tx.clone(),
            ctx.clone(),
            self.tree.clone(),
            self.scope,
            self.settings.top_n.max(500),
        );
        std::thread::spawn(move || {
            let t = shared.read().unwrap_or_else(|e| e.into_inner());
            let result = if t.is_live(scope) {
                analysis::search(&t, scope, &filter, sort, limit)
            } else {
                SearchResult::default()
            };
            drop(t);
            let _ = tx.send(Msg::Search(seq, Arc::new(result)));
            c.request_repaint();
        });
    }

    pub(super) fn search_ui(&mut self, ui: &mut Ui, tree: &Tree) {
        let p = pal(ui);
        if self.search.dirty && !self.search.pending() {
            self.start_search(ui.ctx(), tree);
        }
        let result = self.search.result.clone();
        let subtitle = match &result {
            Some(r) if self.search.pending() => format!("{} matches so far…", fmt_count(r.matches)),
            Some(r) => format!(
                "{} {} · {} · {} on disk",
                fmt_count(r.matches),
                if self.search.folders {
                    "folders"
                } else {
                    "files"
                },
                fmt_size(r.size),
                fmt_size(r.alloc)
            ),
            None => "Searching…".to_string(),
        };
        let (mut reset, mut export) = (false, false);
        let can_reset = !self.search.is_default();
        let busy = self.search.pending();
        Self::page_header(ui, "Search", &subtitle, |ui| {
            if widgets::ghost_button_enabled(ui, "Clear filters", can_reset).clicked() {
                reset = true;
            }
            export = Self::export_button(ui, result.as_ref().map_or(0, |r| r.ids.len()));
            stale_spinner(ui, !busy);
        });
        if let Some(r) = result.as_ref().filter(|_| export) {
            self.export_list(ui.ctx(), r.ids.clone(), "spaceforge-search.csv");
        }
        if reset {
            self.search = SearchState::default();
        }
        self.scope_bar(ui, tree);

        // Filters
        let by_alloc = self.settings.by_alloc;
        let owner_stats = if tree.owner_count() > 1 {
            self.ensure_report(ui.ctx(), tree.generation())
                .map(|(r, _)| r.owners.clone())
        } else {
            None
        };
        let before = (
            self.search.folders,
            self.search.category,
            self.search.ext.clone(),
            self.search.size_ix,
            self.search.age_ix,
            self.search.owner.clone(),
            self.search.sort_ix,
        );
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 36.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                if let Some(i) =
                    widgets::segmented(ui, &["Files", "Folders"], self.search.folders as usize)
                {
                    self.search.folders = i == 1;
                }
                ui.add_space(4.0);
                let combo = |ui: &mut Ui, salt: &str, labels: &[&str], ix: &mut usize, w: f32| {
                    egui::ComboBox::from_id_salt(salt)
                        .width(w)
                        .selected_text(labels[*ix])
                        .show_ui(ui, |ui| {
                            for (i, l) in labels.iter().enumerate() {
                                ui.selectable_value(ix, i, *l);
                            }
                        });
                };
                let sizes: Vec<&str> = SIZE_CHOICES.iter().map(|c| c.0).collect();
                combo(ui, "search-size", &sizes, &mut self.search.size_ix, 118.0);
                let ages: Vec<&str> = AGE_CHOICES.iter().map(|c| c.0).collect();
                combo(ui, "search-age", &ages, &mut self.search.age_ix, 158.0);
                if tree.owner_count() > 1 {
                    let current = self.search.owner.clone();
                    // Largest owners first, with what they hold, once the report is in.
                    let mut owners: Vec<(String, String)> = match &owner_stats {
                        Some(stats) => stats
                            .iter()
                            .filter(|o| o.owner != 0)
                            .map(|o| {
                                let name = tree.owner_name(o.owner).to_string();
                                let size = if by_alloc { o.alloc } else { o.size };
                                (format!("{name} · {}", fmt_size(size)), name)
                            })
                            .collect(),
                        None => Vec::new(),
                    };
                    if owners.is_empty() {
                        owners = (1..tree.owner_count() as u16)
                            .map(|i| {
                                let name = tree.owner_name(i).to_string();
                                (name.clone(), name)
                            })
                            .collect();
                    }
                    egui::ComboBox::from_id_salt("search-owner")
                        .width(170.0)
                        .selected_text(current.as_deref().unwrap_or("Any owner"))
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut self.search.owner, None, "Any owner");
                            for (label, name) in owners {
                                ui.selectable_value(&mut self.search.owner, Some(name), label);
                            }
                        });
                }
                if !self.search.folders {
                    ui.label(RichText::new("Type").color(p.muted));
                    ui.add(
                        egui::TextEdit::singleline(&mut self.search.ext)
                            .hint_text("e.g. iso")
                            .desired_width(70.0),
                    );
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let sorts: Vec<&str> = SORT_CHOICES.iter().map(|c| c.0).collect();
                    combo(ui, "search-sort", &sorts, &mut self.search.sort_ix, 128.0);
                    ui.label(RichText::new("Sort").color(p.muted));
                });
            },
        );
        if !self.search.folders {
            ui.allocate_ui_with_layout(
                vec2(ui.available_width(), 34.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    if widgets::chip(ui, "All kinds", None, self.search.category.is_none())
                        .clicked()
                    {
                        self.search.category = None;
                    }
                    for cat in Category::ALL {
                        if ui.available_width() < 90.0 {
                            break;
                        }
                        let active = self.search.category == Some(cat);
                        if widgets::chip(ui, cat.label(), None, active).clicked() {
                            self.search.category = if active { None } else { Some(cat) };
                        }
                    }
                },
            );
        }
        let after = (
            self.search.folders,
            self.search.category,
            self.search.ext.clone(),
            self.search.size_ix,
            self.search.age_ix,
            self.search.owner.clone(),
            self.search.sort_ix,
        );
        if before != after {
            self.search.dirty = true;
        }
        ui.add_space(2.0);

        match result {
            None => widgets::busy_state(ui, "Searching", ""),
            Some(r) if r.ids.is_empty() => {
                if self.search.pending() {
                    widgets::busy_state(ui, "Searching", "");
                } else {
                    widgets::empty_state(
                        ui,
                        Icon::SEARCH,
                        p.muted,
                        "No matches",
                        "Nothing in the folder in focus fits these filters. Use * and ? as wildcards, for example *.log or report-??.pdf.",
                    );
                }
            }
            Some(r) => {
                widgets::table_card(ui, |ui| {
                    self.node_table(ui, tree, &r.ids, "search");
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clicks_select_one_several_or_a_range() {
        let ids = [10, 11, 12, 13, 14];
        let mut m = HashSet::new();
        let sorted = |m: &HashSet<NodeId>| {
            let mut v: Vec<_> = m.iter().copied().collect();
            v.sort();
            v
        };
        // A plain click selects nothing for a batch; Ctrl+click adds to it.
        mark(&mut m, &ids, None, 11, false, false);
        assert!(m.is_empty());
        mark(&mut m, &ids, Some(11), 13, true, false);
        assert_eq!(sorted(&m), [11, 13]);
        mark(&mut m, &ids, Some(13), 11, true, false);
        assert_eq!(sorted(&m), [13]);
        // Ranges go both ways, and do not depend on a start that is not listed.
        mark(&mut m, &ids, Some(13), 11, false, true);
        assert_eq!(sorted(&m), [11, 12, 13]);
        mark(&mut m, &ids, Some(99), 14, false, true);
        assert_eq!(sorted(&m), [14]);
        mark(&mut m, &ids, Some(10), 11, true, true);
        assert_eq!(sorted(&m), [10, 11, 14]);
        mark(&mut m, &ids, Some(10), 99, false, true);
        assert_eq!(sorted(&m), [10, 11, 14]);
        mark(&mut m, &ids, Some(10), 12, false, false);
        assert!(m.is_empty());
    }
}
