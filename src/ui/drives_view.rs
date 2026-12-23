//! The Drives tab: drive cards, folder picker, what has been scanned.

use super::app::{Action, App, ScanInfo, Tab};
use super::theme::{pal, regular, semibold, Icon};
use super::widgets;
use crate::drives::{Drive, DriveKind};
use crate::scan::Method;
use crate::tree::{flags, NodeId, Tree, ROOT};
use crate::util::{fmt_count, fmt_duration_ms, fmt_percent, fmt_size, percent};
use eframe::egui::{
    self, pos2, vec2, Align, CornerRadius, Frame, Layout, Margin, Rect, RichText, Sense, Stroke, Ui,
};
use std::sync::atomic::Ordering;

const CARD_H: f32 = 176.0;

fn capitalized(s: &str) -> String {
    let mut chars = s.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn method_text(info: &ScanInfo) -> String {
    let how = match info.method {
        Method::Mft => "Fast scan (MFT)",
        Method::Walk => "Folder walk",
    };
    let speed = match ((info.files + info.dirs) * 1000).checked_div(info.elapsed_ms) {
        Some(per_second) => format!(" · {} items/s", fmt_count(per_second)),
        None => String::new(),
    };
    format!("{how} · {}{speed}", fmt_duration_ms(info.elapsed_ms))
}

impl App {
    pub(super) fn scan_info(&self, path: &str) -> Option<&ScanInfo> {
        self.scans
            .iter()
            .find(|s| s.path.eq_ignore_ascii_case(path))
    }

    fn drive_card(&mut self, ui: &mut Ui, drive: &Drive, width: f32) {
        let p = pal(ui);
        let job = self
            .jobs
            .iter()
            .find(|j| j.refresh_of.is_none() && j.path.eq_ignore_ascii_case(&drive.root))
            .map(|j| {
                (
                    j.progress.files.load(Ordering::Relaxed),
                    j.progress.bytes.load(Ordering::Relaxed),
                    j.progress.total_hint.load(Ordering::Relaxed),
                    j.progress.dirs.load(Ordering::Relaxed),
                )
            });
        let info = self.scan_info(&drive.root).cloned();
        let (mut scan, mut cancel, mut open) = (false, false, false);
        Frame::new()
            .fill(p.card)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::same(16))
            .show(ui, |ui| {
                ui.set_width(width - 34.0);
                ui.set_height(CARD_H - 34.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 5.0;
                    // Title row
                    ui.allocate_ui_with_layout(
                        vec2(ui.available_width(), 38.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            let (r, _) = ui.allocate_exact_size(vec2(38.0, 38.0), Sense::hover());
                            ui.painter().rect_filled(
                                r,
                                CornerRadius::same(10),
                                p.accent.gamma_multiply(0.16),
                            );
                            let icon = match drive.kind {
                                DriveKind::Removable => Icon::USB,
                                DriveKind::Network => Icon::NETWORK,
                                _ => Icon::DRIVE,
                            };
                            ui.painter().text(
                                r.center(),
                                egui::Align2::CENTER_CENTER,
                                icon.glyph(),
                                regular(18.0),
                                p.accent,
                            );
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                let letter = drive.root.trim_end_matches('\\');
                                let title = if drive.label.is_empty() {
                                    format!("{} ({letter})", drive.kind.label())
                                } else {
                                    format!("{} ({letter})", drive.label)
                                };
                                ui.add(
                                    egui::Label::new(RichText::new(title).font(semibold(15.5)))
                                        .truncate(),
                                );
                                ui.label(
                                    RichText::new(format!("{} · {}", drive.kind.label(), drive.fs))
                                        .size(12.0)
                                        .color(p.faint),
                                );
                            });
                        },
                    );
                    ui.add_space(4.0);
                    let used = percent(drive.used(), drive.total);
                    let color = if used >= 95.0 {
                        p.danger
                    } else if used >= 85.0 {
                        p.warn
                    } else {
                        p.accent
                    };
                    widgets::usage_bar(ui, 8.0, used / 100.0, color);
                    ui.allocate_ui_with_layout(
                        vec2(ui.available_width(), 20.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.label(
                                RichText::new(format!(
                                    "{} used of {}",
                                    fmt_size(drive.used()),
                                    fmt_size(drive.total)
                                ))
                                .size(13.0),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.label(
                                    RichText::new(format!("{} free", fmt_size(drive.free)))
                                        .font(semibold(13.0))
                                        .color(color),
                                );
                            });
                        },
                    );
                    // Status line
                    let status = if let Some((files, bytes, hint, dirs)) = job {
                        if hint > 0 {
                            format!(
                                "Reading the file table… {}",
                                fmt_percent(percent(files + dirs, hint))
                            )
                        } else {
                            format!("Scanning… {} files · {}", fmt_count(files), fmt_size(bytes))
                        }
                    } else if let Some(info) = &info {
                        method_text(info)
                    } else if drive.fs.eq_ignore_ascii_case("NTFS") && self.elevated {
                        "Not scanned yet · fast scan available".to_string()
                    } else {
                        "Not scanned yet".to_string()
                    };
                    ui.add(
                        egui::Label::new(RichText::new(status).size(12.0).color(p.muted))
                            .truncate(),
                    );
                    ui.add_space(2.0);
                    ui.allocate_ui_with_layout(
                        vec2(ui.available_width(), 34.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            if job.is_some() {
                                ui.add(egui::Spinner::new().size(18.0).color(p.accent));
                                if widgets::ghost_button(ui, &Icon::STOP.with("Stop")).clicked() {
                                    cancel = true;
                                }
                            } else if info.is_some() {
                                if widgets::primary_button(ui, "Open", true).clicked() {
                                    open = true;
                                }
                                if widgets::ghost_button(ui, &Icon::REFRESH.with("Scan again"))
                                    .clicked()
                                {
                                    scan = true;
                                }
                            } else if widgets::primary_button(ui, &Icon::PLAY.with("Scan"), true)
                                .clicked()
                            {
                                scan = true;
                            }
                        },
                    );
                });
            });
        if scan {
            self.actions.push(Action::Scan(drive.root.clone()));
        }
        if cancel {
            self.cancel_scan(&drive.root);
        }
        if open {
            self.open_root(&drive.root);
        }
    }

    /// Switches to the folder tree focused on one scan root.
    fn open_root(&mut self, path: &str) {
        let t = self.tree.read().unwrap_or_else(|e| e.into_inner());
        let root = t
            .roots()
            .into_iter()
            .find(|&r| t.name(r).eq_ignore_ascii_case(path));
        drop(t);
        if let Some(r) = root {
            self.expanded.insert(r);
            self.selected = Some(r);
            self.set_scope(ROOT);
            self.scroll_to = Some(r);
            self.tab = Tab::Tree;
        }
    }

    fn denied_folders(&mut self, tree: &Tree) -> &[NodeId] {
        if self.denied_cache.0 != tree.generation() {
            let mut v = Vec::new();
            for (i, n) in tree.nodes().iter().enumerate() {
                if n.flags & (flags::DENIED | flags::DEAD) == flags::DENIED {
                    v.push(i as NodeId);
                    if v.len() >= 500 {
                        break;
                    }
                }
            }
            self.denied_cache = (tree.generation(), v);
        }
        &self.denied_cache.1
    }

    pub(super) fn drives_ui(&mut self, ui: &mut Ui, tree: &Tree) {
        let p = pal(ui);
        let total: u64 = self.drives.iter().map(|d| d.total).sum();
        let free: u64 = self.drives.iter().map(|d| d.free).sum();
        let subtitle = format!(
            "{} drives · {} free of {}",
            self.drives.len(),
            fmt_size(free),
            fmt_size(total)
        );
        let (mut pick, mut all) = (false, false);
        Self::page_header(ui, "Drives", &subtitle, |ui| {
            if widgets::primary_button(ui, &Icon::FOLDER_OPEN.with("Scan a folder"), true).clicked()
            {
                pick = true;
            }
            if widgets::ghost_button(ui, "Scan all drives").clicked() {
                all = true;
            }
        });
        if pick {
            self.pick_folder(ui.ctx());
        }
        if all {
            for d in self.drives.clone() {
                if d.kind != DriveKind::Network && d.kind != DriveKind::Optical {
                    self.actions.push(Action::Scan(d.root));
                }
            }
        }

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                self.junk_card(ui);
                if !self.elevated
                    && widgets::banner(
                        ui,
                        Icon::SHIELD,
                        p.info,
                        "Fast scan is off. With administrator rights SpaceForge reads NTFS drives in seconds instead of minutes.",
                        Some("Restart as administrator"),
                    )
                {
                    self.restart_elevated(ui.ctx());
                }

                // Drive cards, three to a row.
                let gap = 12.0;
                let per_row = if ui.available_width() > 900.0 { 3 } else { 2 };
                let width = (ui.available_width() - gap * (per_row as f32 - 1.0)) / per_row as f32;
                let drives = self.drives.clone();
                for row in drives.chunks(per_row) {
                    ui.allocate_ui_with_layout(
                        vec2(ui.available_width(), CARD_H),
                        Layout::left_to_right(Align::Min),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = gap;
                            for d in row {
                                self.drive_card(ui, d, width);
                            }
                        },
                    );
                    ui.add_space(4.0);
                }
                if drives.is_empty() {
                    widgets::card(ui, |ui| {
                        ui.label(RichText::new("No drives were found.").color(p.muted));
                    });
                }

                // Folders: recent paths.
                if !self.settings.recent.is_empty() && !self.demo {
                    ui.add_space(6.0);
                    widgets::section(ui, "Recent");
                    ui.horizontal_wrapped(|ui| {
                        for path in self.settings.recent.clone() {
                            if widgets::chip(ui, &Icon::FOLDER.with(&path), None, false).clicked() {
                                self.actions.push(Action::Scan(path));
                            }
                        }
                    });
                }

                // What is in the view right now.
                if !self.scans.is_empty() {
                    ui.add_space(8.0);
                    widgets::section(ui, "In this view");
                    self.scans_table(ui, tree);
                }

                // Folders that could not be read.
                let utc = self.utc_offset;
                let denied: Vec<NodeId> = self.denied_folders(tree).to_vec();
                if !denied.is_empty() {
                    ui.add_space(8.0);
                    widgets::section(
                        ui,
                        &format!(
                            "Folders that could not be read ({}{})",
                            denied.len(),
                            if denied.len() >= 500 { "+" } else { "" }
                        ),
                    );
                    ui.label(
                        RichText::new(if self.elevated {
                            "Windows keeps these closed even for administrators; the fast scan still counts their contents."
                        } else {
                            "Their contents are not counted. Restart as administrator to include them."
                        })
                        .color(p.muted),
                    );
                    let _ = utc;
                    widgets::card(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for &id in denied.iter().take(40) {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(Icon::LOCK.glyph()).color(p.danger));
                                widgets::path_label(ui, &tree.path(id), 13.0, false, p.text);
                            });
                        }
                        if denied.len() > 40 {
                            ui.label(
                                RichText::new(format!("and {} more", denied.len() - 40))
                                    .color(p.faint),
                            );
                        }
                    });
                }
                ui.add_space(12.0);
            });
    }

    fn scans_table(&mut self, ui: &mut Ui, tree: &Tree) {
        let p = pal(ui);
        let roots = tree.roots();
        Frame::new()
            .fill(p.card)
            .stroke(Stroke::new(1.0_f32, p.border))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(6, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 0.0;
                let width = ui.available_width();
                for info in self.scans.clone() {
                    let root = roots
                        .iter()
                        .copied()
                        .find(|&r| tree.name(r).eq_ignore_ascii_case(&info.path));
                    let (rect, resp) = ui.allocate_exact_size(vec2(width, 52.0), Sense::click());
                    if resp.hovered() {
                        ui.painter().rect_filled(
                            rect.shrink2(vec2(0.0, 1.0)),
                            CornerRadius::same(8),
                            p.hover,
                        );
                    }
                    let cy = rect.center().y;
                    ui.painter().text(
                        pos2(rect.left() + 26.0, cy),
                        egui::Align2::CENTER_CENTER,
                        Icon::FOLDER.glyph(),
                        regular(17.0),
                        p.accent,
                    );
                    let name_w = (width - 52.0 - 460.0).max(140.0);
                    let top = Rect::from_min_size(
                        pos2(rect.left() + 52.0, rect.top() + 7.0),
                        vec2(name_w, 20.0),
                    );
                    widgets::text_in(ui, top, &info.path, semibold(14.0), p.text);
                    let mut sub = method_text(&info);
                    if info.denied > 0 {
                        sub.push_str(&format!(
                            " · {} {} not readable",
                            info.denied,
                            if info.denied == 1 {
                                "folder"
                            } else {
                                "folders"
                            }
                        ));
                    }
                    if !info.note.is_empty() {
                        sub.push_str(" · ");
                        sub.push_str(&info.note);
                    }
                    let bottom = Rect::from_min_size(
                        pos2(rect.left() + 52.0, rect.top() + 27.0),
                        vec2(width - 52.0 - 370.0, 18.0),
                    );
                    // What changed since the scan before goes first: it is the news.
                    let mut bottom = bottom;
                    if let Some(since) = &info.since {
                        let text = format!("{} · ", capitalized(&since.sentence(self.utc_offset)));
                        let color = match since.size {
                            d if d > 0 => p.warn,
                            d if d < 0 => p.good,
                            _ => p.muted,
                        };
                        let (w, _) = widgets::name_in(ui, bottom, &text, semibold(12.0), color);
                        bottom.min.x += w;
                    }
                    widgets::text_in(ui, bottom, &sub, regular(12.0), p.muted);
                    // Live numbers from the tree (they change after deletes).
                    let (size, alloc, files) = root
                        .map(|r| {
                            let n = tree.node(r);
                            (n.size, n.alloc, n.files as u64)
                        })
                        .unwrap_or((info.size, info.alloc, info.files));
                    let x = rect.right() - 360.0;
                    widgets::text_in_right(
                        ui,
                        Rect::from_min_size(pos2(x, rect.top() + 7.0), vec2(200.0, 20.0)),
                        &fmt_size(size),
                        semibold(14.0),
                        p.text,
                    );
                    widgets::text_in_right(
                        ui,
                        Rect::from_min_size(pos2(x, rect.top() + 27.0), vec2(200.0, 18.0)),
                        &format!("{} on disk · {} files", fmt_size(alloc), fmt_count(files)),
                        regular(12.0),
                        p.muted,
                    );
                    // Row buttons
                    let mut child = ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(Rect::from_min_max(
                                pos2(rect.right() - 148.0, rect.top() + 9.0),
                                pos2(rect.right() - 8.0, rect.bottom() - 9.0),
                            ))
                            .layout(Layout::right_to_left(Align::Center))
                            .id_salt(("scan-row", &info.path)),
                    );
                    if widgets::icon_button(&mut child, Icon::CLOSE, "Remove from the view")
                        .clicked()
                    {
                        if let Some(r) = root {
                            self.actions.push(Action::CloseRoot(r));
                        }
                    }
                    if widgets::icon_button(&mut child, Icon::REFRESH, "Scan again").clicked() {
                        self.actions.push(Action::Scan(info.path.clone()));
                    }
                    if let Some(since) = &info.since {
                        if widgets::icon_button(
                            &mut child,
                            Icon::COMPARE,
                            "See what changed since the scan before",
                        )
                        .clicked()
                        {
                            self.show_changes_since(&since.snapshot);
                        }
                    }
                    if resp.clicked() {
                        self.open_root(&info.path);
                    }
                }
            });
    }
}
