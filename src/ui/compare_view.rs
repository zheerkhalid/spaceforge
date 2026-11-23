//! The Compare tab: saved snapshots and what changed between two scans.

use super::app::{App, Msg, Tab};
use super::theme::{pal, regular, semibold, Icon};
use super::widgets;
use crate::snapshot::{self, Change, Diff, SnapshotMeta};
use crate::tree::Tree;
use crate::util::{fmt_count, fmt_datetime, fmt_delta, fmt_size};
use eframe::egui::{
    self, pos2, vec2, Align, Align2, CornerRadius, Frame, Layout, Margin, Rect, RichText, Sense,
    Stroke, Ui,
};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

const ROW_H: f32 = 32.0;

#[derive(Default)]
pub struct CompareState {
    /// Saved snapshots, newest first.
    pub snapshots: Vec<(PathBuf, SnapshotMeta)>,
    /// The older side: an index into `snapshots`.
    pub old: Option<usize>,
    /// The newer side: an index into `snapshots`, or `None` for the current scan.
    pub new: Option<usize>,
    pub diff: Option<Arc<Diff>>,
    pub error: Option<String>,
    /// What the diff on screen compares (older, newer).
    pub compared: Option<(String, String)>,
    /// 0 = all changes as a tree, 1 = grew most, 2 = shrank most.
    pub mode: usize,
    /// For the top lists: 0 = folders, 1 = files.
    pub kind: usize,
    pub expanded: HashSet<u32>,
    rows: Vec<(u32, u16)>,
    rows_dirty: bool,
    seq: u64,
    pending: Option<u64>,
    /// The selection the last comparison was started for.
    started_for: Option<(usize, Option<usize>, u64)>,
}

impl CompareState {
    /// Replaces the list (after a save, a delete or an automatic snapshot)
    /// and keeps the two picked snapshots picked, wherever they are now.
    pub fn set_snapshots(&mut self, list: Vec<(PathBuf, SnapshotMeta)>) {
        let keep = |i: Option<usize>, old: &[(PathBuf, SnapshotMeta)]| {
            i.and_then(|i| old.get(i))
                .and_then(|(p, _)| list.iter().position(|(q, _)| q == p))
        };
        let (old, new) = (
            keep(self.old, &self.snapshots),
            keep(self.new, &self.snapshots),
        );
        let moved = old != self.old || new != self.new;
        // A picked "newer" side that is gone must not silently turn into
        // "the current scan".
        let lost_new = self.new.is_some() && new.is_none();
        self.old = if lost_new { None } else { old };
        self.new = new;
        if let (false, Some((_, _, generation))) = (lost_new, self.started_for) {
            if moved {
                // Same comparison, new positions: nothing to compute again.
                self.started_for = self.old.map(|o| (o, self.new, generation));
            }
        }
        self.snapshots = list;
    }

    pub fn receive(&mut self, seq: u64, result: Result<Arc<Diff>, String>) {
        if self.pending != Some(seq) {
            return;
        }
        self.pending = None;
        match result {
            Ok(d) => {
                self.expanded.clear();
                // Open the scan roots so the first level of changes shows.
                if let Some(root) = d.nodes.first() {
                    self.expanded.extend(root.children.iter().copied());
                }
                self.diff = Some(d);
                self.error = None;
            }
            Err(e) => {
                self.diff = None;
                self.error = Some(e);
            }
        }
        self.rows_dirty = true;
    }

    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }

    /// Invented snapshots and a ready comparison for `--demo`.
    pub fn load_demo(&mut self, now: i64) {
        let day = 86_400;
        let old = crate::demo::tree(now, true);
        let new = crate::demo::tree(now, false);
        let meta = |t: &Tree, created: i64, label: &str| {
            let r = t.node(crate::tree::ROOT);
            SnapshotMeta {
                created,
                label: label.to_string(),
                roots: t.roots().iter().map(|&x| t.name(x).to_string()).collect(),
                files: r.files as u64,
                dirs: r.dirs as u64,
                size: r.size,
                alloc: r.alloc,
            }
        };
        let dir = PathBuf::from("C:\\Users\\Alex\\AppData\\Local\\SpaceForge\\snapshots");
        self.snapshots = vec![
            (
                dir.join("scan-latest.sfsnap"),
                meta(&new, now - 2 * day - 4000, "After the photo import"),
            ),
            (
                dir.join("scan-last-month.sfsnap"),
                meta(&old, now - 31 * day - 9000, "Monthly check"),
            ),
            (
                dir.join("scan-spring.sfsnap"),
                meta(&old, now - 190 * day - 20_000, "Before the big cleanup"),
            ),
        ];
        self.old = Some(1);
        self.new = None;
        self.started_for = Some((1, None, 0));
        self.compared = Some(("Monthly check".into(), "Current scan".into()));
        let d = Arc::new(snapshot::compare(&old, &new));
        self.seq = 1;
        self.pending = Some(1);
        self.receive(1, Ok(d.clone()));
        // Open a few levels so the first look already tells the story.
        for (i, n) in d.nodes.iter().enumerate() {
            if n.is_dir && matches!(n.name.as_str(), "Users" | "Alex" | "Games") {
                self.expanded.insert(i as u32);
            }
        }
        self.mode = 0;
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        self.rows_dirty = false;
        let Some(diff) = &self.diff else { return };
        if diff.nodes.is_empty() {
            return;
        }
        match self.mode {
            0 => {
                let mut stack: Vec<(u32, u16)> = diff.nodes[0]
                    .children
                    .iter()
                    .rev()
                    .map(|&c| (c, 0))
                    .collect();
                while let Some((i, depth)) = stack.pop() {
                    self.rows.push((i, depth));
                    if self.expanded.contains(&i) {
                        let n = &diff.nodes[i as usize];
                        stack.extend(n.children.iter().rev().map(|&c| (c, depth + 1)));
                    }
                }
            }
            m => {
                for i in diff.top(300, m == 1, self.kind == 0) {
                    self.rows.push((i, 0));
                }
            }
        }
    }
}

fn snapshot_title(meta: &SnapshotMeta, utc_offset: i64) -> String {
    let when = fmt_datetime(meta.created, utc_offset);
    if meta.label.is_empty() {
        when
    } else {
        format!("{} · {when}", meta.label)
    }
}

impl App {
    pub(super) fn snapshot_dir(&self) -> PathBuf {
        self.app_dir.join("snapshots")
    }

    pub(super) fn reload_snapshots(&mut self, ctx: &egui::Context) {
        if self.demo {
            return;
        }
        let (tx, c, dir) = (self.tx.clone(), ctx.clone(), self.snapshot_dir());
        std::thread::spawn(move || {
            let mut list: Vec<(PathBuf, SnapshotMeta)> = std::fs::read_dir(&dir)
                .map(|rd| {
                    rd.flatten()
                        .map(|e| e.path())
                        .filter(|p| {
                            p.extension()
                                .map(|x| x.eq_ignore_ascii_case(snapshot::EXTENSION))
                                .unwrap_or(false)
                        })
                        .filter_map(|p| snapshot::read_meta(&p).ok().map(|m| (p, m)))
                        .collect()
                })
                .unwrap_or_default();
            list.sort_by_key(|(_, m)| std::cmp::Reverse(m.created));
            let _ = tx.send(Msg::Snapshots(list));
            c.request_repaint();
        });
    }

    /// Saves everything in the view as a snapshot in the app's own folder.
    pub(super) fn save_snapshot(&mut self, ctx: &egui::Context) {
        if self.demo {
            self.toast("Demo mode: nothing is written to this PC.", false);
            return;
        }
        let now = crate::util::now_unix();
        let stamp = fmt_datetime(now, self.utc_offset)
            .replace([':', ' '], "-")
            .to_string();
        let dir = self.snapshot_dir();
        let label = self
            .scans
            .iter()
            .map(|s| s.path.clone())
            .collect::<Vec<_>>()
            .join(", ");
        let (tx, c, shared) = (self.tx.clone(), ctx.clone(), self.tree.clone());
        std::thread::spawn(move || {
            let result = std::fs::create_dir_all(&dir)
                .map_err(|e| format!("Could not create the snapshot folder: {e}"))
                .and_then(|_| {
                    let mut path = dir.join(format!("scan-{stamp}.{}", snapshot::EXTENSION));
                    let mut n = 2;
                    while path.exists() {
                        path = dir.join(format!("scan-{stamp}-{n}.{}", snapshot::EXTENSION));
                        n += 1;
                    }
                    let t = shared.read().unwrap_or_else(|e| e.into_inner());
                    if t.is_empty() {
                        return Err("There is no scan to save yet.".to_string());
                    }
                    snapshot::save(&t, &path, &label, now).map(|_| path)
                });
            let _ = tx.send(Msg::SnapshotSaved(result));
            c.request_repaint();
        });
    }

    fn open_snapshot_file(&mut self, ctx: &egui::Context) {
        if self.demo {
            self.toast("Demo mode: nothing on this PC is read.", false);
            return;
        }
        let (tx, c) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let Some(path) = rfd::FileDialog::new()
                .set_title("Open a snapshot")
                .add_filter("SpaceForge snapshot", &[snapshot::EXTENSION])
                .pick_file()
            else {
                return;
            };
            let result = snapshot::read_meta(&path).map(|m| (path, m));
            let _ = tx.send(Msg::SnapshotOpened(result));
            c.request_repaint();
        });
    }

    fn start_compare(&mut self, ctx: &egui::Context, generation: u64) {
        let Some(old_ix) = self.compare.old else {
            return;
        };
        let Some((old_path, old_meta)) = self.compare.snapshots.get(old_ix).cloned() else {
            return;
        };
        let new = self
            .compare
            .new
            .and_then(|i| self.compare.snapshots.get(i).cloned());
        self.compare.started_for = Some((old_ix, self.compare.new, generation));
        self.compare.compared = Some((
            snapshot_title(&old_meta, self.utc_offset),
            new.as_ref()
                .map(|(_, m)| snapshot_title(m, self.utc_offset))
                .unwrap_or_else(|| "Current scan".to_string()),
        ));
        if self.demo {
            return;
        }
        self.compare.seq += 1;
        let seq = self.compare.seq;
        self.compare.pending = Some(seq);
        let (tx, c, shared) = (self.tx.clone(), ctx.clone(), self.tree.clone());
        std::thread::spawn(move || {
            let result = snapshot::load(&old_path).and_then(|(_, old)| match new {
                Some((p, _)) => {
                    let (_, newer) = snapshot::load(&p)?;
                    Ok(snapshot::compare(&old, &newer))
                }
                None => {
                    let t = shared.read().unwrap_or_else(|e| e.into_inner());
                    if t.is_empty() {
                        return Err(
                            "Scan something first, or pick a second snapshot to compare with."
                                .to_string(),
                        );
                    }
                    // Only what both hold: a drive that is in the window but not
                    // in the snapshot has not "appeared".
                    snapshot::compare_common(&old, &t)
                }
            });
            let _ = tx.send(Msg::Diff(seq, result.map(Arc::new)));
            c.request_repaint();
        });
    }

    /// Opens the Compare page with `path` as the older side and the scan in
    /// the window as the newer one.
    pub(super) fn show_changes_since(&mut self, path: &std::path::Path) {
        let index = match self.compare.snapshots.iter().position(|(p, _)| p == path) {
            Some(i) => i,
            None if self.demo => return,
            None => match snapshot::read_meta(path) {
                Ok(meta) => {
                    self.compare.snapshots.insert(0, (path.to_path_buf(), meta));
                    if let Some(n) = self.compare.new.as_mut() {
                        *n += 1;
                    }
                    0
                }
                Err(e) => {
                    self.toast(e, true);
                    return;
                }
            },
        };
        self.compare.old = Some(index);
        self.compare.new = None;
        self.tab = Tab::Compare;
    }

    fn delete_snapshot(&mut self, ctx: &egui::Context, index: usize) {
        if self.demo {
            self.toast("Demo mode: nothing on this PC is changed.", false);
            return;
        }
        let Some((path, _)) = self.compare.snapshots.get(index).cloned() else {
            return;
        };
        // Only files in SpaceForge's own snapshot folder are ever removed;
        // snapshots opened from elsewhere are just dropped from the list.
        if path.parent() == Some(self.snapshot_dir().as_path()) {
            if let Err(e) = std::fs::remove_file(&path) {
                self.toast(format!("Could not delete the snapshot: {e}"), true);
                return;
            }
        }
        self.compare.snapshots.remove(index);
        self.compare.old = None;
        self.compare.new = None;
        self.compare.diff = None;
        self.compare.compared = None;
        self.compare.started_for = None;
        self.reload_snapshots(ctx);
    }

    pub(super) fn compare_ui(&mut self, ui: &mut Ui, tree: &Tree) {
        let p = pal(ui);
        let (mut save, mut open) = (false, false);
        Self::page_header(
            ui,
            "Compare",
            "Save a snapshot of a scan, then see later what grew, shrank, appeared or went away.",
            |ui| {
                if widgets::primary_button(ui, &Icon::SAVE.with("Save snapshot"), !tree.is_empty())
                    .clicked()
                {
                    save = true;
                }
                if widgets::ghost_button(ui, "Open file").clicked() {
                    open = true;
                }
            },
        );
        if save {
            self.save_snapshot(ui.ctx());
        }
        if open {
            self.open_snapshot_file(ui.ctx());
        }

        if self.compare.snapshots.is_empty() {
            widgets::empty_state(
                ui,
                Icon::COMPARE,
                p.accent,
                "No snapshots yet",
                "A snapshot remembers every folder and file size of a scan. Save one now and compare it with a later scan to find out what is filling the drive.",
            );
            return;
        }

        // Snapshot list.
        let list_h = (self.compare.snapshots.len() as f32 * 40.0 + 12.0).min(132.0);
        let mut delete: Option<usize> = None;
        Frame::new()
            .fill(p.card)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(6, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.set_height(list_h);
                ui.spacing_mut().item_spacing.y = 0.0;
                let width = ui.available_width();
                egui::ScrollArea::vertical()
                    .id_salt("snapshots")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (i, (_, meta)) in self.compare.snapshots.clone().iter().enumerate() {
                            let (rect, resp) =
                                ui.allocate_exact_size(vec2(width, 40.0), Sense::click());
                            let is_old = self.compare.old == Some(i);
                            let is_new = self.compare.new == Some(i);
                            if is_old || is_new {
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
                            ui.painter().text(
                                pos2(rect.left() + 24.0, rect.center().y),
                                Align2::CENTER_CENTER,
                                Icon::HISTORY.glyph(),
                                regular(15.0),
                                if is_old { p.accent } else { p.muted },
                            );
                            let name_w = (width - 48.0 - 470.0).max(160.0);
                            widgets::text_in(
                                ui,
                                Rect::from_min_size(
                                    pos2(rect.left() + 48.0, rect.top()),
                                    vec2(name_w, 40.0),
                                ),
                                &snapshot_title(meta, self.utc_offset),
                                semibold(13.5),
                                p.text,
                            );
                            let mut x = rect.left() + 48.0 + name_w;
                            widgets::text_in(
                                ui,
                                Rect::from_min_size(pos2(x, rect.top()), vec2(150.0, 40.0)),
                                &meta.roots.join(", "),
                                regular(12.5),
                                p.muted,
                            );
                            x += 150.0;
                            widgets::text_in_right(
                                ui,
                                Rect::from_min_size(pos2(x, rect.top()), vec2(84.0, 40.0)),
                                &fmt_size(meta.size),
                                semibold(13.0),
                                p.text,
                            );
                            x += 96.0;
                            widgets::text_in_right(
                                ui,
                                Rect::from_min_size(pos2(x, rect.top()), vec2(104.0, 40.0)),
                                &format!("{} files", fmt_count(meta.files)),
                                regular(12.5),
                                p.muted,
                            );
                            x += 116.0;
                            if is_old {
                                widgets::paint_badge(
                                    ui,
                                    Rect::from_min_size(pos2(x, rect.top()), vec2(70.0, 40.0)),
                                    "older",
                                    p.accent,
                                );
                            } else if is_new {
                                widgets::paint_badge(
                                    ui,
                                    Rect::from_min_size(pos2(x, rect.top()), vec2(70.0, 40.0)),
                                    "newer",
                                    p.info,
                                );
                            }
                            let mut child = ui.new_child(
                                egui::UiBuilder::new()
                                    .max_rect(Rect::from_min_max(
                                        pos2(rect.right() - 44.0, rect.top() + 4.0),
                                        pos2(rect.right() - 8.0, rect.bottom() - 4.0),
                                    ))
                                    .layout(Layout::right_to_left(Align::Center))
                                    .id_salt(("snap-row", i)),
                            );
                            if widgets::icon_button(&mut child, Icon::DELETE, "Delete this snapshot")
                                .clicked()
                            {
                                delete = Some(i);
                            } else if resp
                                .on_hover_text(
                                    "Click: use as the older side. Shift+click: use as the newer side.",
                                )
                                .clicked()
                            {
                                if ui.input(|inp| inp.modifiers.shift) {
                                    self.compare.new = if is_new { None } else { Some(i) };
                                } else {
                                    self.compare.old = Some(i);
                                    if self.compare.new == Some(i) {
                                        self.compare.new = None;
                                    }
                                }
                            }
                        }
                    });
            });
        if let Some(i) = delete {
            self.delete_snapshot(ui.ctx(), i);
            return;
        }

        // Start (or restart) the comparison when the selection changed.
        if let Some(old) = self.compare.old {
            let generation = if self.compare.new.is_none() {
                tree.generation()
            } else {
                0
            };
            let wanted = Some((old, self.compare.new, generation));
            if self.compare.started_for != wanted && !self.compare.pending() {
                self.start_compare(ui.ctx(), generation);
            }
        }

        ui.add_space(4.0);
        let Some(diff) = self.compare.diff.clone() else {
            if self.compare.pending() {
                widgets::busy_state(
                    ui,
                    "Comparing",
                    "Loading the snapshot and matching folders.",
                );
            } else if let Some(e) = self.compare.error.clone() {
                widgets::empty_state(ui, Icon::ERROR, p.danger, "Could not compare", &e);
            } else {
                widgets::empty_state(
                    ui,
                    Icon::COMPARE,
                    p.muted,
                    "Pick a snapshot",
                    "Click a snapshot to compare it with the current scan. Shift+click a second one to compare two snapshots.",
                );
            }
            return;
        };
        let Some(root) = diff.nodes.first() else {
            return;
        };

        // Summary and mode switches.
        let (mut mode, mut kind) = (self.compare.mode, self.compare.kind);
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 36.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                let (a, b) = self.compare.compared.clone().unwrap_or_default();
                let delta = root.delta();
                let color = if delta > 0 {
                    p.warn
                } else if delta < 0 {
                    p.good
                } else {
                    p.muted
                };
                ui.label(
                    RichText::new(fmt_delta(delta))
                        .font(semibold(18.0))
                        .color(color),
                );
                ui.add(
                    egui::Label::new(
                        RichText::new(format!(
                            "{} → {}  ·  {a} → {b}",
                            fmt_size(root.old_size),
                            fmt_size(root.new_size)
                        ))
                        .color(p.muted),
                    )
                    .truncate(),
                );
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if mode != 0 {
                        if let Some(i) = widgets::segmented(ui, &["Folders", "Files"], kind) {
                            kind = i;
                        }
                    }
                    if let Some(i) =
                        widgets::segmented(ui, &["All changes", "Grew most", "Shrank most"], mode)
                    {
                        mode = i;
                    }
                    if self.compare.pending() {
                        ui.add(egui::Spinner::new().size(16.0).color(p.accent));
                    }
                });
            },
        );
        if mode != self.compare.mode || kind != self.compare.kind {
            self.compare.mode = mode;
            self.compare.kind = kind;
            self.compare.rows_dirty = true;
        }
        if self.compare.rows_dirty {
            self.compare.rebuild_rows();
        }

        if self.compare.rows.is_empty() {
            widgets::empty_state(
                ui,
                Icon::DONE,
                p.good,
                "Nothing here",
                if mode == 0 {
                    "The two scans are identical."
                } else {
                    "No entry of this kind changed in that direction."
                },
            );
            return;
        }

        widgets::table_card(ui, |ui| {
            let width = ui.available_width();
            let (hrect, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
            ui.painter().hline(
                hrect.x_range().shrink(6.0),
                hrect.bottom() - 1.0,
                Stroke::new(1.0_f32, p.border),
            );
            let (w_change, w_old, w_new, w_delta, w_files) = (96.0, 96.0, 96.0, 110.0, 100.0);
            let w_name = width - w_change - w_old - w_new - w_delta - w_files - 12.0;
            let mut x = hrect.left() + 12.0;
            let head = |x: f32, w: f32, text: &str, right: bool| {
                let r =
                    Rect::from_min_max(pos2(x, hrect.top()), pos2(x + w - 12.0, hrect.bottom()));
                if right {
                    widgets::text_in_right(ui, r, text, semibold(12.0), p.faint);
                } else {
                    widgets::text_in(ui, r, text, semibold(12.0), p.faint);
                }
            };
            head(x, w_name, "NAME", false);
            x += w_name;
            head(x, w_change, "CHANGE", false);
            x += w_change;
            head(x, w_old, "BEFORE", true);
            x += w_old;
            head(x, w_new, "AFTER", true);
            x += w_new;
            head(x, w_delta, "DIFFERENCE", true);
            x += w_delta;
            head(x, w_files, "FILES", true);

            ui.spacing_mut().item_spacing.y = 0.0;
            let mut toggle = None;
            let tree_mode = self.compare.mode == 0;
            egui::ScrollArea::vertical()
                .id_salt("diff-rows")
                .auto_shrink([false, false])
                .show_rows(ui, ROW_H, self.compare.rows.len(), |ui, range| {
                    for &(i, depth) in &self.compare.rows[range] {
                        let n = &diff.nodes[i as usize];
                        let (rect, resp) =
                            ui.allocate_exact_size(vec2(width, ROW_H), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(
                                rect.shrink2(vec2(0.0, 1.0)),
                                CornerRadius::same(7),
                                p.hover,
                            );
                        }
                        let cy = rect.center().y;
                        let mut x = rect.left() + 12.0;
                        let indent = (depth as f32 * 18.0).min(w_name - 140.0).max(0.0);
                        let has_kids = tree_mode && !n.children.is_empty();
                        if has_kids {
                            let glyph = if self.compare.expanded.contains(&i) {
                                Icon::CHEVRON_DOWN
                            } else {
                                Icon::CHEVRON_RIGHT
                            };
                            ui.painter().text(
                                pos2(x + indent + 8.0, cy),
                                Align2::CENTER_CENTER,
                                glyph.glyph(),
                                regular(10.0),
                                p.muted,
                            );
                        }
                        ui.painter().text(
                            pos2(x + indent + 30.0, cy),
                            Align2::CENTER_CENTER,
                            if n.is_dir {
                                Icon::FOLDER.glyph()
                            } else {
                                Icon::DOCUMENT.glyph()
                            },
                            regular(14.0),
                            if n.is_dir { p.warn } else { p.muted },
                        );
                        let label = if tree_mode {
                            n.name.clone()
                        } else {
                            diff.path(i)
                        };
                        let name_rect = Rect::from_min_max(
                            pos2(x + indent + 44.0, rect.top()),
                            pos2(x + w_name - 12.0, rect.bottom()),
                        );
                        let cut = widgets::text_in(
                            ui,
                            name_rect,
                            &label,
                            if n.is_dir {
                                semibold(13.5)
                            } else {
                                regular(13.5)
                            },
                            p.text,
                        );
                        x += w_name;
                        let (text, color) = match n.change {
                            Change::Added => ("new", p.warn),
                            Change::Removed => ("gone", p.good),
                            Change::Grew => ("grew", p.warn),
                            Change::Shrank => ("shrank", p.good),
                            Change::Same => ("same", p.muted),
                        };
                        widgets::paint_badge(
                            ui,
                            Rect::from_min_size(pos2(x, rect.top()), vec2(w_change, ROW_H)),
                            text,
                            color,
                        );
                        x += w_change;
                        let cell = |x: f32, w: f32| {
                            Rect::from_min_max(
                                pos2(x, rect.top()),
                                pos2(x + w - 12.0, rect.bottom()),
                            )
                        };
                        let dash = "–".to_string();
                        widgets::text_in_right(
                            ui,
                            cell(x, w_old),
                            &if n.change == Change::Added {
                                dash.clone()
                            } else {
                                fmt_size(n.old_size)
                            },
                            regular(13.0),
                            p.muted,
                        );
                        x += w_old;
                        widgets::text_in_right(
                            ui,
                            cell(x, w_new),
                            &if n.change == Change::Removed {
                                dash
                            } else {
                                fmt_size(n.new_size)
                            },
                            regular(13.0),
                            p.muted,
                        );
                        x += w_new;
                        let delta = n.delta();
                        widgets::text_in_right(
                            ui,
                            cell(x, w_delta),
                            &fmt_delta(delta),
                            semibold(13.5),
                            if delta > 0 {
                                p.warn
                            } else if delta < 0 {
                                p.good
                            } else {
                                p.muted
                            },
                        );
                        x += w_delta;
                        let df = n.delta_files();
                        let files = if !n.is_dir || df == 0 {
                            String::new()
                        } else if df > 0 {
                            format!("+{}", fmt_count(df as u64))
                        } else {
                            format!("-{}", fmt_count(df.unsigned_abs()))
                        };
                        widgets::text_in_right(
                            ui,
                            cell(x, w_files),
                            &files,
                            regular(13.0),
                            p.muted,
                        );
                        if resp.clicked() && has_kids {
                            toggle = Some(i);
                        }
                        let path = diff.path(i);
                        let resp = if cut || !tree_mode {
                            resp.on_hover_text(&path)
                        } else {
                            resp
                        };
                        resp.context_menu(|ui| {
                            if ui.button(Icon::COPY.with("Copy path")).clicked() {
                                ui.ctx().copy_text(path.clone());
                                ui.close_menu();
                            }
                        });
                    }
                });
            if let Some(i) = toggle {
                if !self.compare.expanded.remove(&i) {
                    self.compare.expanded.insert(i);
                }
                self.compare.rows_dirty = true;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, created: i64) -> (PathBuf, SnapshotMeta) {
        (
            PathBuf::from(name),
            SnapshotMeta {
                created,
                ..Default::default()
            },
        )
    }

    #[test]
    fn picked_snapshots_stay_picked_when_the_list_changes() {
        let mut c = CompareState {
            snapshots: vec![entry("b", 2), entry("a", 1)],
            old: Some(1),
            new: Some(0),
            started_for: Some((1, Some(0), 7)),
            ..Default::default()
        };
        // An automatic snapshot appears at the top: both picks move down.
        c.set_snapshots(vec![entry("auto", 3), entry("b", 2), entry("a", 1)]);
        assert_eq!((c.old, c.new), (Some(2), Some(1)));
        assert_eq!(c.started_for, Some((2, Some(1), 7)));
        assert_eq!(c.snapshots.len(), 3);
        // The same list again changes nothing.
        c.set_snapshots(vec![entry("auto", 3), entry("b", 2), entry("a", 1)]);
        assert_eq!((c.old, c.new), (Some(2), Some(1)));
        // The newer side is deleted: the comparison is dropped rather than
        // quietly turned into "against the current scan".
        c.set_snapshots(vec![entry("auto", 3), entry("a", 1)]);
        assert_eq!((c.old, c.new), (None, None));
        // Picking against the current scan survives too.
        c.old = Some(1);
        c.set_snapshots(vec![entry("a", 1)]);
        assert_eq!((c.old, c.new), (Some(0), None));
    }
}
