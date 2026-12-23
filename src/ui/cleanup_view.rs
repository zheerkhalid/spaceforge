//! The Cleanup tab: suggestions for what could go, ticked by the user and
//! sent to the Recycle Bin after a confirmation. Nothing is ever ticked or
//! removed on its own.

use super::app::{App, Left, Msg};
use super::theme::{pal, pal_ctx, regular, semibold, Icon, Palette};
use super::tree_view::paint_node_icon;
use super::widgets;
use crate::cleanup::{self, Item, Kind, Rules, Suggestions};
use crate::remove::Target;
use crate::sys;
use crate::tree::{flags, NodeId, Tree, ROOT};
use crate::util::{fmt_age, fmt_count, fmt_date, fmt_size};
use eframe::egui::{
    self, pos2, vec2, Align, Color32, CornerRadius, Frame, Layout, Margin, Rect, RichText, Sense,
    Stroke, Ui,
};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

const ROW_H: f32 = 44.0;
/// How many paths the confirmation spells out.
const CONFIRM_LINES: usize = 6;

/// What a list of suggestions was computed for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CleanupKey {
    pub generation: u64,
    pub scope: NodeId,
    pub by_alloc: bool,
}

/// The ticked entries, waiting for the user's yes or no.
pub struct Batch {
    pub items: Vec<(NodeId, Target)>,
    pub size: u64,
    pub files: u64,
}

#[derive(Default)]
pub struct CleanupState {
    pub result: Option<(CleanupKey, Arc<Suggestions>)>,
    pub pending: Option<CleanupKey>,
    /// What the user ticked. Never filled by SpaceForge itself.
    pub checked: HashSet<NodeId>,
    /// Show one kind of suggestion only.
    pub filter: Option<Kind>,
    pub confirm: Option<Batch>,
    /// A batch is on its way to the Recycle Bin.
    pub busy: bool,
    /// What the Recycle Bin holds: bytes and items.
    pub bin: Option<(u64, u64)>,
    pub bin_asked: Option<Instant>,
    /// Show the suggestions from the scan instead of the junk cleaner.
    pub from_scan: bool,
    /// For the demo screenshot of the confirmation: tick a few entries once.
    pub demo_pick: bool,
}

impl CleanupState {
    pub fn receive(&mut self, key: CleanupKey, result: Arc<Suggestions>) {
        if self.pending == Some(key) {
            self.pending = None;
        }
        // A tick only counts while its entry is still on the list.
        let listed: HashSet<NodeId> = result.items().map(|i| i.id).collect();
        self.checked.retain(|id| listed.contains(id));
        self.result = Some((key, result));
    }

    /// The scan was replaced: node ids mean something else now.
    pub fn forget(&mut self) {
        self.result = None;
        self.pending = None;
        self.checked.clear();
        self.confirm = None;
    }
}

fn kind_color(p: &Palette, kind: Kind) -> Color32 {
    match kind {
        Kind::Temp => p.warn,
        Kind::Cache => p.info,
        Kind::Dumps => p.danger,
        Kind::Downloads => p.accent,
        Kind::LargeOld => p.good,
    }
}

/// The entries to show: one kind, or all of them. All of them come kind by
/// kind, the throwaway data first and the user's own files last, each kind
/// with its largest entry first.
fn visible(s: &Suggestions, tree: &Tree, filter: Option<Kind>) -> Vec<Item> {
    s.items()
        .filter(|i| filter.is_none_or(|k| k == i.kind) && tree.is_live(i.id))
        .copied()
        .collect()
}

/// Bytes in the kinds that are throwaway data by nature. Old downloads and
/// large old files are the user's own and are not promised as "can go".
fn throwaway(s: &Suggestions, by_alloc: bool) -> u64 {
    [Kind::Temp, Kind::Cache, Kind::Dumps]
        .iter()
        .map(|&k| {
            let g = s.group(k);
            if by_alloc {
                g.alloc
            } else {
                g.size
            }
        })
        .sum()
}

/// The live entries without those inside another one of them: a folder takes
/// its contents along.
fn outermost(tree: &Tree, picked: Vec<NodeId>) -> Vec<NodeId> {
    let all: HashSet<NodeId> = picked.into_iter().filter(|&id| tree.is_live(id)).collect();
    let inside = |id: NodeId| {
        let mut up = tree.node(id).parent;
        while up != ROOT && up != crate::tree::NONE {
            if all.contains(&up) {
                return true;
            }
            up = tree.node(up).parent;
        }
        false
    };
    all.iter().copied().filter(|&id| !inside(id)).collect()
}

pub(super) fn items_text(n: u64) -> String {
    format!("{} {}", fmt_count(n), if n == 1 { "item" } else { "items" })
}

impl App {
    /// The suggestions for the current scope if they are ready; otherwise
    /// starts computing them and returns the previous list meanwhile.
    fn ensure_cleanup(
        &mut self,
        ctx: &egui::Context,
        generation: u64,
    ) -> Option<(Arc<Suggestions>, bool)> {
        let key = CleanupKey {
            generation,
            scope: self.scope,
            by_alloc: self.settings.by_alloc,
        };
        let fresh = self.cleanup.result.as_ref().is_some_and(|(k, _)| *k == key);
        if !fresh && self.cleanup.pending != Some(key) {
            self.cleanup.pending = Some(key);
            let (tx, c, shared, now) = (self.tx.clone(), ctx.clone(), self.tree.clone(), self.now);
            std::thread::spawn(move || {
                let t = shared.read().unwrap_or_else(|e| e.into_inner());
                let rules = Rules {
                    by_alloc: key.by_alloc,
                    ..Rules::new(now)
                };
                let found = cleanup::suggest(&t, key.scope, &rules);
                drop(t);
                let _ = tx.send(Msg::Cleanup(key, Arc::new(found)));
                c.request_repaint();
            });
        }
        self.cleanup
            .result
            .as_ref()
            .map(|(_, s)| (s.clone(), fresh))
    }

    /// Asks Windows now and then how full the Recycle Bin is.
    fn poll_recycle_bin(&mut self, ctx: &egui::Context) {
        if self.demo {
            self.cleanup.bin = Some((2_576_980_378, 37));
            return;
        }
        let due = self
            .cleanup
            .bin_asked
            .is_none_or(|t| t.elapsed() > Duration::from_secs(30));
        if !due {
            return;
        }
        self.cleanup.bin_asked = Some(Instant::now());
        let (tx, c) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(Msg::RecycleBin(sys::recycle_bin_usage()));
            c.request_repaint();
        });
    }

    fn export_cleanup(&mut self, ctx: &egui::Context, list: Arc<Suggestions>) {
        if self.demo {
            self.toast("Demo mode: nothing is written to this PC.", false);
            return;
        }
        let (tx, c, shared, utc_offset) = (
            self.tx.clone(),
            ctx.clone(),
            self.tree.clone(),
            self.utc_offset,
        );
        std::thread::spawn(move || {
            let Some(path) = rfd::FileDialog::new()
                .set_title("Export the cleanup suggestions")
                .set_file_name("spaceforge-cleanup.csv")
                .add_filter("CSV table", &["csv"])
                .save_file()
            else {
                return;
            };
            let t = shared.read().unwrap_or_else(|e| e.into_inner());
            let result = cleanup::export_csv(&t, &list, utc_offset, &path).map(|rows| (path, rows));
            drop(t);
            let _ = tx.send(Msg::Exported(result));
            c.request_repaint();
        });
    }

    /// Turns the picked entries into a question for the user.
    pub(super) fn ask_batch(&mut self, tree: &Tree, picked: Vec<NodeId>) {
        let mut picked = outermost(tree, picked);
        picked.sort_by(|&a, &b| tree.node(b).size.cmp(&tree.node(a).size).then(a.cmp(&b)));
        let mut batch = Batch {
            items: Vec::with_capacity(picked.len()),
            size: 0,
            files: 0,
        };
        let mut refused = 0;
        for id in picked {
            let n = tree.node(id);
            let path = tree.path(id);
            if n.has(flags::ROOT) || sys::is_protected_path(&path) {
                refused += 1;
                continue;
            }
            batch.size += n.size;
            batch.files += if n.is_dir() { n.files as u64 } else { 1 };
            batch.items.push((id, self.target(tree, id)));
        }
        if refused > 0 {
            self.toast(
                format!(
                    "{} are protected and stay where they are.",
                    items_text(refused)
                ),
                true,
            );
        }
        if !batch.items.is_empty() {
            self.cleanup.confirm = Some(batch);
        }
    }

    fn run_batch(&mut self, ctx: &egui::Context, batch: Batch) {
        if self.demo {
            // Nothing real exists: just take the entries out of the invented scan.
            let mut t = self.tree.write().unwrap_or_else(|e| e.into_inner());
            for (id, _) in &batch.items {
                if t.is_live(*id) {
                    t.remove(*id);
                }
                self.cleanup.checked.remove(id);
                self.marked.remove(id);
            }
            drop(t);
            self.tree_rows_dirty = true;
            self.toast(
                format!(
                    "Demo: {} removed from the view ({}). Nothing on this PC was touched.",
                    items_text(batch.items.len() as u64),
                    fmt_size(batch.size)
                ),
                false,
            );
            return;
        }
        self.cleanup.busy = true;
        let (tx, c) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let (mut done, mut failed) = (Vec::new(), Vec::new());
            for (id, target) in batch.items {
                match target.remove(false) {
                    Ok(()) => done.push((id, target.path)),
                    Err(e) => {
                        let left = Left::after(&target, false);
                        failed.push((id, target.path, e, left));
                    }
                }
            }
            let _ = tx.send(Msg::BatchDeleted { done, failed });
            c.request_repaint();
        });
    }

    /// "Move these to the Recycle Bin?" for the ticked entries.
    pub(super) fn batch_dialog(&mut self, ctx: &egui::Context) {
        let Some(batch) = &self.cleanup.confirm else {
            return;
        };
        let p = pal_ctx(ctx);
        let mut decision: Option<bool> = None;
        let modal = egui::Modal::new(egui::Id::new("confirm-cleanup"))
            .frame(
                Frame::new()
                    .fill(p.card)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(22)),
            )
            .show(ctx, |ui| {
                ui.set_width(540.0);
                ui.label(
                    RichText::new(format!(
                        "Move {} to the Recycle Bin?",
                        items_text(batch.items.len() as u64)
                    ))
                    .font(semibold(19.0)),
                );
                ui.add_space(2.0);
                ui.label(
                    RichText::new(
                        "They stay in the Recycle Bin until you empty it, so you can bring them \
                         back, and the space is freed only then. If one is too large for the \
                         bin, Windows asks before deleting it for good.",
                    )
                    .color(p.muted),
                );
                ui.add_space(6.0);
                Frame::new()
                    .fill(p.bg)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing.y = 3.0;
                        for (_, target) in batch.items.iter().take(CONFIRM_LINES) {
                            widgets::path_label(ui, &target.path, 13.0, false, p.text);
                        }
                        if batch.items.len() > CONFIRM_LINES {
                            ui.label(
                                RichText::new(format!(
                                    "and {} more",
                                    fmt_count((batch.items.len() - CONFIRM_LINES) as u64)
                                ))
                                .color(p.faint),
                            );
                        }
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(format!(
                                "{} · {} files",
                                fmt_size(batch.size),
                                fmt_count(batch.files)
                            ))
                            .font(semibold(14.0)),
                        );
                    });
                ui.add_space(8.0);
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), 36.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        if widgets::danger_button(ui, "Move to Recycle Bin", true).clicked() {
                            decision = Some(true);
                        }
                        if widgets::ghost_button(ui, "Cancel").clicked() {
                            decision = Some(false);
                        }
                    },
                );
            });
        if modal.should_close() && decision.is_none() {
            decision = Some(false);
        }
        match decision {
            Some(true) => {
                if let Some(batch) = self.cleanup.confirm.take() {
                    self.run_batch(ctx, batch);
                }
            }
            Some(false) => self.cleanup.confirm = None,
            None => {}
        }
    }

    /// The Cleanup page: the junk cleaner, and suggestions from the scan.
    pub(super) fn cleanup_page(&mut self, ui: &mut Ui, tree: &Tree) {
        let names = ["Junk files", "Suggestions from your scan"];
        ui.horizontal(|ui| {
            if let Some(i) = widgets::segmented(ui, &names, self.cleanup.from_scan as usize) {
                self.cleanup.from_scan = i == 1;
            }
        });
        ui.add_space(4.0);
        if !self.cleanup.from_scan {
            self.junk_ui(ui);
        } else if tree.is_empty() {
            self.nothing_scanned(ui);
        } else {
            self.cleanup_ui(ui, tree);
        }
    }

    fn cleanup_ui(&mut self, ui: &mut Ui, tree: &Tree) {
        let p = pal(ui);
        let by_alloc = self.settings.by_alloc;
        let found = self.ensure_cleanup(ui.ctx(), tree.generation());
        self.poll_recycle_bin(ui.ctx());
        let bytes = |i: &Item| if by_alloc { i.alloc } else { i.size };

        let rows: Vec<Item> = found
            .as_ref()
            .map(|(s, _)| visible(s, tree, self.cleanup.filter))
            .unwrap_or_default();
        if self.cleanup.demo_pick && !rows.is_empty() {
            // Screenshot of the confirmation: as if the user had ticked these.
            self.cleanup.demo_pick = false;
            self.cleanup.checked = rows
                .iter()
                .filter(|i| i.kind == Kind::Temp)
                .take(4)
                .map(|i| i.id)
                .collect();
            self.ask_batch(tree, self.cleanup.checked.iter().copied().collect());
        }
        self.cleanup.checked.retain(|&id| tree.is_live(id));
        let picked = self.cleanup.checked.len() as u64;
        let picked_bytes: u64 = self
            .cleanup
            .checked
            .iter()
            .map(|&id| {
                let n = tree.node(id);
                if by_alloc {
                    n.alloc
                } else {
                    n.size
                }
            })
            .sum();

        let subtitle = match &found {
            None => "Looking through the scan…".to_string(),
            Some((s, _)) if s.is_empty() => {
                "Suggestions for what could go. Nothing is removed unless you say so.".to_string()
            }
            Some((s, _)) => format!(
                "{} in temporary files, caches and crash dumps. Nothing is ticked for you.",
                fmt_size(throwaway(s, by_alloc))
            ),
        };
        let (mut ask, mut export) = (false, false);
        let busy = self.cleanup.busy;
        let has_rows = found.as_ref().is_some_and(|(s, _)| !s.is_empty());
        Self::page_header(ui, "Suggestions from your scan", &subtitle, |ui| {
            let label = if picked == 0 {
                "Move to Recycle Bin".to_string()
            } else {
                format!(
                    "Move {} to Recycle Bin · {}",
                    items_text(picked),
                    fmt_size(picked_bytes)
                )
            };
            if widgets::danger_button(ui, &Icon::DELETE.with(&label), picked > 0 && !busy).clicked()
            {
                ask = true;
            }
            if widgets::ghost_button_enabled(ui, &Icon::EXPORT.with("Export list"), has_rows)
                .clicked()
            {
                export = true;
            }
            if busy {
                ui.add(egui::Spinner::new().size(16.0).color(p.accent));
            }
        });
        self.scope_bar(ui, tree);

        let Some((list, _)) = found else {
            widgets::busy_state(ui, "Looking for things to clean up", "");
            return;
        };
        if export {
            self.export_cleanup(ui.ctx(), list.clone());
        }
        if ask {
            self.ask_batch(tree, self.cleanup.checked.iter().copied().collect());
        }

        // The kinds of suggestion.
        let mut open_bin = false;
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 32.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if widgets::chip(ui, "All", None, self.cleanup.filter.is_none()).clicked() {
                    self.cleanup.filter = None;
                }
                for g in &list.groups {
                    if g.count == 0 {
                        continue;
                    }
                    let label = format!(
                        "{} · {}",
                        g.kind.label(),
                        fmt_size(if by_alloc { g.alloc } else { g.size })
                    );
                    let active = self.cleanup.filter == Some(g.kind);
                    if widgets::chip(ui, &label, None, active)
                        .on_hover_text(g.kind.hint())
                        .clicked()
                    {
                        self.cleanup.filter = if active { None } else { Some(g.kind) };
                    }
                }
            },
        );

        if list.is_empty() {
            widgets::empty_state(
                ui,
                Icon::DONE,
                p.good,
                "Nothing stands out",
                "No temporary files, caches, crash dumps, old downloads or large old files were found here. Scan a whole drive to look everywhere.",
            );
            return;
        }

        // One line about the kind that is shown.
        let hint = match self.cleanup.filter {
            Some(kind) => {
                let g = list.group(kind);
                let mut text = kind.hint().to_string();
                if g.count > g.items.len() as u64 {
                    text.push_str(&format!(
                        " Showing the largest {} of {}.",
                        fmt_count(g.items.len() as u64),
                        fmt_count(g.count)
                    ));
                }
                text
            }
            None => "Click a row to tick it. Old downloads and large old files are your own: look before you tick."
                .to_string(),
        };
        // The hint on the left, the Recycle Bin on the right.
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 30.0),
            Layout::right_to_left(Align::Center),
            |ui| {
                if let Some((size, items)) = self.cleanup.bin {
                    if widgets::ghost_button(ui, "Open")
                        .on_hover_text(
                            "Open the Recycle Bin to restore items or to empty it. \
                             Emptying it is what frees the space.",
                        )
                        .clicked()
                    {
                        open_bin = true;
                    }
                    ui.label(
                        RichText::new(format!(
                            "Recycle Bin: {} in {}",
                            fmt_size(size),
                            items_text(items)
                        ))
                        .size(13.0)
                        .color(p.muted),
                    );
                    ui.add_space(10.0);
                }
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(hint).size(12.5).color(p.muted)).truncate(),
                    );
                });
            },
        );
        if open_bin {
            if let Err(e) = sys::open_recycle_bin() {
                self.toast(e, !self.demo);
            }
        }

        let mut toggle: Option<NodeId> = None;
        let mut select: Option<NodeId> = None;
        let mut all: Option<bool> = None;
        widgets::table_card(ui, |ui| {
            let width = ui.available_width();
            let (hrect, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
            ui.painter().hline(
                hrect.x_range().shrink(6.0),
                hrect.bottom() - 1.0,
                Stroke::new(1.0_f32, p.border),
            );
            let (w_kind, w_files, w_size, w_date) = (176.0, 84.0, 92.0, 150.0);
            let name_x = hrect.left() + 84.0;
            let name_w = (width - 84.0 - w_kind - w_files - w_size - w_date - 12.0).max(140.0);

            // Tick or untick everything that is shown.
            let shown_checked = rows
                .iter()
                .filter(|i| self.cleanup.checked.contains(&i.id))
                .count();
            let state = match shown_checked {
                0 => Some(false),
                n if n == rows.len() => Some(true),
                _ => None,
            };
            let box_rect = Rect::from_min_size(
                pos2(hrect.left() + 12.0, hrect.top()),
                vec2(24.0, hrect.height()),
            );
            let box_resp = ui
                .interact(box_rect, ui.id().with("cleanup-all"), Sense::click())
                .on_hover_text("Tick or untick everything shown");
            widgets::paint_checkbox(ui, box_rect, state, box_resp.hovered());
            if box_resp.clicked() {
                all = Some(state != Some(true));
            }
            let head = |x: f32, w: f32, text: &str, right: bool| {
                let r =
                    Rect::from_min_max(pos2(x, hrect.top()), pos2(x + w - 12.0, hrect.bottom()));
                if right {
                    widgets::text_in_right(ui, r, text, semibold(12.0), p.faint);
                } else {
                    widgets::text_in(ui, r, text, semibold(12.0), p.faint);
                }
            };
            head(name_x, name_w, "NAME AND LOCATION", false);
            let mut x = name_x + name_w;
            head(x, w_kind, "WHY", false);
            x += w_kind;
            head(x, w_files, "FILES", true);
            x += w_files;
            head(x, w_size, if by_alloc { "ON DISK" } else { "SIZE" }, true);
            x += w_size;
            head(x, w_date, "LAST CHANGED", true);

            ui.spacing_mut().item_spacing.y = 0.0;
            egui::ScrollArea::vertical()
                .id_salt("cleanup-rows")
                .auto_shrink([false, false])
                .show_rows(ui, ROW_H, rows.len(), |ui, range| {
                    for item in &rows[range] {
                        let id = item.id;
                        let (rect, resp) =
                            ui.allocate_exact_size(vec2(width, ROW_H), Sense::click());
                        let checked = self.cleanup.checked.contains(&id);
                        if checked || self.selected == Some(id) {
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
                        widgets::paint_checkbox(
                            ui,
                            Rect::from_min_size(
                                pos2(rect.left() + 12.0, rect.top()),
                                vec2(24.0, ROW_H),
                            ),
                            Some(checked),
                            resp.hovered(),
                        );
                        paint_node_icon(ui, pos2(rect.left() + 60.0, cy), tree, id);
                        // Name on top, the folder it is in below.
                        widgets::text_in(
                            ui,
                            Rect::from_min_size(
                                pos2(name_x, rect.top() + 5.0),
                                vec2(name_w - 14.0, 19.0),
                            ),
                            tree.name(id),
                            semibold(13.5),
                            p.text,
                        );
                        let parent = tree.node(id).parent;
                        let location = if parent == ROOT {
                            String::new()
                        } else {
                            tree.path(parent)
                        };
                        widgets::text_in(
                            ui,
                            Rect::from_min_size(
                                pos2(name_x, rect.top() + 23.0),
                                vec2(name_w - 14.0, 17.0),
                            ),
                            &location,
                            regular(12.0),
                            p.muted,
                        );
                        let mut x = name_x + name_w;
                        widgets::paint_badge(
                            ui,
                            Rect::from_min_size(pos2(x, rect.top()), vec2(w_kind - 12.0, ROW_H)),
                            item.kind.label(),
                            kind_color(&p, item.kind),
                        );
                        x += w_kind;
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
                        let files = if item.is_dir {
                            fmt_count(item.files)
                        } else {
                            String::new()
                        };
                        cell(w_files, &files, false);
                        cell(w_size, &fmt_size(bytes(item)), true);
                        let date = fmt_date(item.mtime, self.utc_offset);
                        let when = if date.is_empty() {
                            String::new()
                        } else {
                            format!("{date} · {}", fmt_age(item.mtime, self.now))
                        };
                        cell(w_date, &when, false);

                        if resp.clicked() {
                            toggle = Some(id);
                        }
                        if resp.secondary_clicked() {
                            select = Some(id);
                        }
                        resp.context_menu(|ui| self.node_menu(ui, tree, id));
                    }
                });
        });
        if let Some(id) = toggle {
            if !self.cleanup.checked.remove(&id) {
                self.cleanup.checked.insert(id);
            }
            self.selected = Some(id);
        }
        if let Some(id) = select {
            self.selected = Some(id);
        }
        match all {
            Some(true) => self.cleanup.checked.extend(rows.iter().map(|i| i.id)),
            Some(false) => {
                for i in &rows {
                    self.cleanup.checked.remove(&i.id);
                }
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> (Tree, Suggestions) {
        let mut t = Tree::new();
        let c = t.add_root("C:\\", 0);
        let temp = t.add(c, "Temp", flags::DIR, 0, 0, 0);
        t.add(temp, "small.tmp", 0, 10, 4096, 5);
        t.add(temp, "big.tmp", 0, 9000, 8192, 5);
        t.add(c, "crash.dmp", 0, 500, 16_384, 5);
        t.aggregate();
        let s = cleanup::suggest(&t, ROOT, &Rules::new(1_800_000_000));
        (t, s)
    }

    #[test]
    fn everything_is_shown_largest_first_and_kinds_can_be_picked() {
        let (mut t, s) = sample();
        let names = |rows: &[Item], t: &Tree| -> Vec<String> {
            rows.iter().map(|i| t.name(i.id).to_string()).collect()
        };
        // Kind by kind (throwaway data first), the largest first within a kind.
        let all = visible(&s, &t, None);
        assert_eq!(names(&all, &t), ["big.tmp", "small.tmp", "crash.dmp"]);
        let dumps = visible(&s, &t, Some(Kind::Dumps));
        assert_eq!(names(&dumps, &t), ["crash.dmp"]);
        assert!(visible(&s, &t, Some(Kind::Cache)).is_empty());
        // Only throwaway data is promised as space that can come back.
        assert_eq!(throwaway(&s, false), 9510);
        assert_eq!(throwaway(&s, true), 4096 + 8192 + 16_384);
        // What was deleted meanwhile drops out without a new search.
        let big = all[0].id;
        t.remove(big);
        assert_eq!(
            names(&visible(&s, &t, None), &t),
            ["small.tmp", "crash.dmp"]
        );
    }

    #[test]
    fn a_picked_folder_takes_its_picked_files_along() {
        let (mut t, _) = sample();
        let mut ids = Vec::new();
        t.walk(ROOT, |id, _| ids.push(id));
        let id = |name: &str| *ids.iter().find(|&&i| t.name(i) == name).unwrap();
        let (temp, big, dump) = (id("Temp"), id("big.tmp"), id("crash.dmp"));
        let mut left = outermost(&t, vec![big, temp, dump, big]);
        left.sort();
        let mut want = vec![temp, dump];
        want.sort();
        assert_eq!(left, want);
        t.remove(temp);
        assert_eq!(outermost(&t, vec![big, temp, dump]), [dump]);
    }

    #[test]
    fn ticks_do_not_survive_their_entry() {
        let (t, s) = sample();
        let key = CleanupKey {
            generation: t.generation(),
            scope: ROOT,
            by_alloc: false,
        };
        let mut state = CleanupState::default();
        assert!(state.checked.is_empty(), "nothing is ticked to begin with");
        let first = s.items().next().unwrap().id;
        state.checked.insert(first);
        state.checked.insert(4242);
        state.pending = Some(key);
        state.receive(key, Arc::new(s));
        assert_eq!(state.pending, None);
        assert_eq!(state.checked.len(), 1);
        assert!(state.checked.contains(&first));
        state.forget();
        assert!(state.checked.is_empty() && state.result.is_none());
        assert_eq!(items_text(1), "1 item");
        assert_eq!(items_text(1200), "1,200 items");
    }
}
