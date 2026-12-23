//! The junk cleaner: scan, look at what was found, clean what is ticked.

use super::app::{App, Msg, Tab};
use super::theme::{pal, pal_ctx, regular, semibold, Icon, Palette};
use super::widgets;
use crate::junk::log::{self, Entry, Source};
use crate::junk::scan::Root;
use crate::junk::{
    self, demo, elevated, Act, Block, Found, Group, Level, Outcome, Places, Progress, RealSystem,
    Reason, Report, RULES,
};
use crate::sys;
use crate::util::{fmt_age, fmt_count, fmt_datetime, fmt_size, now_unix};
use eframe::egui::{
    self, pos2, vec2, Align, Color32, CornerRadius, Frame, Layout, Margin, Rect, RichText, Sense,
    Stroke, Ui,
};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

const ROW_H: f32 = 56.0;
const FILE_ROW_H: f32 = 40.0;
/// Files listed in the "Show files" window.
const MAX_FILES: usize = 5000;

pub const KEPT: &str = "Always kept: sign-ins, history, address bar suggestions, passwords, \
                        bookmarks, open tabs and form data.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    #[default]
    Start,
    Scanning,
    Result,
    Cleaning,
    Done,
}

/// The files of one rule, open in a window.
pub struct FileList {
    pub id: &'static str,
    rows: Vec<(usize, usize)>,
}

#[derive(Default)]
pub struct JunkState {
    pub step: Step,
    pub report: Option<Arc<Report>>,
    pub progress: Arc<Progress>,
    /// Counts scans, so that a late result of an old one is dropped.
    pub run: u64,
    pub confirm: bool,
    pub files: Option<FileList>,
    pub outcome: Option<Outcome>,
    /// What went wrong as a whole, in words.
    pub problems: Vec<String>,
    /// Earlier cleanings, newest first; `None` = not read yet.
    pub history: Option<Vec<Entry>>,
    /// For the demo screenshots of what is further down on a page.
    pub show_end: bool,
    /// The text box for a new exclusion in the settings.
    pub new_exclusion: String,
}

impl JunkState {
    pub fn busy(&self) -> bool {
        matches!(self.step, Step::Scanning | Step::Cleaning)
    }
}

fn level_color(p: &Palette, level: Level) -> Color32 {
    match level {
        Level::Recommended => p.good,
        Level::Optional => p.info,
        Level::Careful => p.warn,
    }
}

fn files_text(n: u64) -> String {
    format!("{} {}", fmt_count(n), if n == 1 { "file" } else { "files" })
}

/// Why a row cannot be ticked, in words the user can act on.
fn block_text(f: &Found) -> Option<String> {
    match &f.block {
        Some(Block::Running(name)) => Some(format!(
            "{name} is running. Close it and scan again, or leave it out."
        )),
        Some(Block::RestartPending) => {
            Some("An update waits for a restart. Restart Windows first.".into())
        }
        None => None,
    }
}

/// The size column: what is known, and that there may be more.
fn size_text(f: &Found) -> String {
    match (f.unseen, f.bytes) {
        (true, 0) => "Size not known yet".into(),
        (true, b) => format!("{} or more", fmt_size(b)),
        (false, b) => fmt_size(b),
    }
}

impl App {
    fn junk_ids(&self, report: &Report) -> Vec<&'static str> {
        report
            .found
            .iter()
            .filter(|f| f.ready() && self.settings.clean_ticked(f.rule))
            .map(|f| f.rule.id)
            .collect()
    }

    pub(super) fn save_junk_settings(&mut self) {
        if !self.demo {
            if let Err(e) = self.settings.save(&self.app_dir) {
                self.toast(e, true);
            }
        }
    }

    /// What was found no longer fits the settings: look again first.
    pub(super) fn forget_junk(&mut self) {
        if !self.junk.busy() {
            self.junk.report = None;
            self.junk.confirm = false;
            self.junk.files = None;
            self.junk.step = Step::Start;
        }
    }

    fn junk_history(&mut self) -> &[Entry] {
        let (demo, dir, now) = (self.demo, &self.app_dir, self.now);
        self.junk.history.get_or_insert_with(|| {
            if demo {
                [(9, 1_890_000_000), (41, 2_460_000_000), (73, 3_120_000_000)]
                    .iter()
                    .map(|&(days, freed)| Entry {
                        at: now - days * 86_400,
                        freed,
                        files: freed / 210_000,
                        ..Default::default()
                    })
                    .collect()
            } else {
                log::load(dir)
            }
        })
    }

    /// The reminder, when the user asked for one and it is time.
    pub(super) fn junk_reminder(&mut self) -> Option<String> {
        if self.settings.clean_remind_days == 0 {
            return None;
        }
        let last = self.junk_history().first().map(|e| e.at);
        let now = self.now;
        self.settings.clean_due(last, now).then(|| match last {
            Some(at) => format!(
                "Your reminder: the last cleaning was {} ago.",
                fmt_age(at, now)
            ),
            None => "Your reminder: time to look for junk.".into(),
        })
    }

    pub(super) fn start_junk_scan(&mut self, ctx: &egui::Context) {
        self.tab = Tab::Cleanup;
        self.cleanup.from_scan = false;
        if self.junk.busy() {
            return;
        }
        self.junk.run += 1;
        self.junk.confirm = false;
        self.junk.files = None;
        self.junk.outcome = None;
        self.junk.problems.clear();
        self.junk.progress = Arc::new(Progress::default());
        if self.demo {
            self.junk.report = Some(Arc::new(demo::report()));
            self.junk.step = Step::Result;
            return;
        }
        self.junk.report = None;
        self.junk.step = Step::Scanning;
        let (tx, c, run) = (self.tx.clone(), ctx.clone(), self.junk.run);
        let (opts, progress) = (
            self.settings.clean_options(now_unix()),
            self.junk.progress.clone(),
        );
        std::thread::spawn(move || {
            let result = Places::real()
                .map(|places| Arc::new(junk::scan(&places, &RealSystem, &opts, None, &progress)));
            let _ = tx.send(Msg::JunkFound(run, result));
            c.request_repaint();
        });
    }

    pub(super) fn junk_found(&mut self, run: u64, result: Result<Arc<Report>, String>) {
        if run != self.junk.run || self.junk.step != Step::Scanning {
            return;
        }
        match result {
            Ok(r) if r.stopped => self.junk.step = Step::Start,
            Ok(r) => {
                self.junk.report = Some(r);
                self.junk.step = Step::Result;
            }
            Err(e) => {
                self.junk.step = Step::Start;
                self.toast(e, true);
            }
        }
    }

    pub(super) fn start_cleaning(&mut self, ctx: &egui::Context) {
        let Some(report) = self.junk.report.clone() else {
            return;
        };
        let ids = self.junk_ids(&report);
        if ids.is_empty() || self.junk.busy() {
            return;
        }
        if self.demo {
            self.junk.outcome = Some(demo::outcome(&report, &ids));
            self.junk.step = Step::Done;
            return;
        }
        self.junk.step = Step::Cleaning;
        self.junk.progress = Arc::new(Progress::default());
        let (tx, c, elevated) = (self.tx.clone(), ctx.clone(), self.elevated);
        let (opts, progress, dir) = (
            self.settings.clean_options(now_unix()),
            self.junk.progress.clone(),
            self.app_dir.clone(),
        );
        std::thread::spawn(move || {
            let mut problems = Vec::new();
            // What needs more rights goes to a copy that has them.
            let (admin, own): (Vec<&str>, Vec<&str>) = ids
                .iter()
                .partition(|id| !elevated && junk::rule(id).is_some_and(|r| r.admin));
            let mut all = Places::real()
                .and_then(|places| {
                    junk::clean(&places, &RealSystem, &report, &own, &opts, &progress)
                })
                .unwrap_or_else(|e| {
                    problems.push(e);
                    Outcome::default()
                });
            if !admin.is_empty() && !all.stopped {
                match elevated::ask(&admin, !opts.exclusions.is_empty()) {
                    Ok(o) => all.rules.extend(o.rules),
                    Err(e) => problems.push(e),
                }
            }
            if !all.rules.is_empty() {
                let entry = Entry::of(&all, now_unix(), Source::Window);
                problems.extend(log::append(&dir, entry).err());
            }
            let _ = tx.send(Msg::JunkCleaned(all, problems));
            c.request_repaint();
        });
    }

    pub(super) fn junk_cleaned(&mut self, outcome: Outcome, problems: Vec<String>) {
        self.junk.outcome = Some(outcome);
        self.junk.problems = problems;
        self.junk.report = None;
        self.junk.history = None;
        self.junk.step = Step::Done;
        self.cleanup.bin_asked = None;
        self.drives = crate::drives::list();
        self.now = now_unix();
    }

    fn exclude(&mut self, ctx: &egui::Context, what: String) {
        if !self.settings.clean_exclude.contains(&what) {
            self.settings.clean_exclude.push(what);
            self.save_junk_settings();
        }
        if self.demo {
            self.toast("Demo mode: the invented list stays as it is.", false);
        } else {
            self.toast("Added to the exclusion list. Scanning again.", false);
            self.start_junk_scan(ctx);
        }
    }

    // ----------------------------------------------------------------------------------
    // The page
    // ----------------------------------------------------------------------------------

    pub(super) fn junk_ui(&mut self, ui: &mut Ui) {
        match self.junk.step {
            Step::Start => self.junk_start(ui),
            Step::Scanning | Step::Cleaning => self.junk_working(ui),
            Step::Result => self.junk_result(ui),
            Step::Done => self.junk_done(ui),
        }
    }

    fn junk_start(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        Self::page_header(
            ui,
            "Clean up junk",
            "Temporary files, crash reports and caches that programs build again by themselves.",
            |_| {},
        );
        let mut start = false;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                widgets::card(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.add_space(22.0);
                        let (rect, _) = ui.allocate_exact_size(vec2(76.0, 76.0), Sense::hover());
                        ui.painter().circle_filled(
                            rect.center(),
                            38.0,
                            p.accent.gamma_multiply(0.14),
                        );
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            Icon::BROOM.glyph(),
                            regular(32.0),
                            p.accent,
                        );
                        ui.add_space(10.0);
                        ui.label(RichText::new("See what can go, then decide").font(semibold(20.0)));
                        ui.label(
                            RichText::new(
                                "The scan only looks. Nothing is deleted before you have seen the list and said yes.",
                            )
                            .color(p.muted),
                        );
                        ui.add_space(12.0);
                        if widgets::primary_button(ui, &Icon::SEARCH.with("Scan for junk"), true)
                            .clicked()
                        {
                            start = true;
                        }
                        ui.add_space(18.0);
                    });
                });
                ui.add_space(8.0);
                widgets::banner(ui, Icon::LOCK, p.good, KEPT, None);
                self.junk_history_ui(ui);
            });
        if start {
            self.start_junk_scan(ui.ctx());
        }
    }

    fn junk_history_ui(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let utc = self.utc_offset;
        let list: Vec<Entry> = self.junk_history().to_vec();
        if list.is_empty() {
            return;
        }
        let total: u64 = list.iter().map(|e| e.freed).sum();
        ui.add_space(8.0);
        widgets::section(ui, "Earlier cleanings");
        widgets::card(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            for e in list.iter().take(8) {
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), 22.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        let when = fmt_datetime(e.at, utc);
                        let (at, _) = ui.allocate_exact_size(vec2(140.0, 20.0), Sense::hover());
                        widgets::text_in(ui, at, &when, regular(14.0), p.muted);
                        ui.label(RichText::new(fmt_size(e.freed)).font(semibold(14.0)));
                        let mut text = files_text(e.files);
                        if e.source == Source::CommandLine {
                            text.push_str(" · command line");
                        }
                        ui.label(RichText::new(text).color(p.muted));
                    },
                );
            }
            widgets::divider(ui);
            ui.label(
                RichText::new(format!(
                    "{} freed in {} cleanings",
                    fmt_size(total),
                    fmt_count(list.len() as u64)
                ))
                .size(13.0)
                .color(p.muted),
            );
        });
    }

    fn junk_working(&mut self, ui: &mut Ui) {
        let cleaning = self.junk.step == Step::Cleaning;
        let progress = self.junk.progress.clone();
        let rule = &RULES[progress.rule.load(Ordering::Relaxed).min(RULES.len() - 1)];
        let (files, bytes) = (
            progress.files.load(Ordering::Relaxed),
            progress.bytes.load(Ordering::Relaxed),
        );
        let stopping = progress.cancel.load(Ordering::Relaxed);
        widgets::busy_state(
            ui,
            match (stopping, cleaning) {
                (true, _) => "Stopping",
                (_, true) => "Cleaning",
                _ => "Looking for junk",
            },
            &format!(
                "{} · {} {} · {}",
                rule.name,
                files_text(files),
                if cleaning { "deleted" } else { "found" },
                fmt_size(bytes)
            ),
        );
        ui.vertical_centered(|ui| {
            ui.add_space(8.0);
            if cleaning {
                let p = pal(ui);
                ui.label(
                    RichText::new(
                        "If you ticked items that need administrator rights, Windows asks once.",
                    )
                    .size(12.5)
                    .color(p.faint),
                );
                ui.add_space(6.0);
            }
            if widgets::ghost_button_enabled(ui, &Icon::STOP.with("Stop"), !stopping).clicked() {
                progress.cancel.store(true, Ordering::Relaxed);
            }
        });
        ui.ctx().request_repaint_after(Duration::from_millis(100));
    }

    fn junk_result(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let Some(report) = self.junk.report.clone() else {
            self.junk.step = Step::Start;
            return;
        };
        let ids = self.junk_ids(&report);
        let ticked: Vec<&Found> = report
            .found
            .iter()
            .filter(|f| ids.contains(&f.rule.id))
            .collect();
        let bytes: u64 = ticked.iter().map(|f| f.bytes).sum();
        let more = ticked.iter().any(|f| f.unseen);
        let subtitle = if report.found.is_empty() {
            "The scan is complete.".to_string()
        } else {
            let all: u64 = report.found.iter().map(|f| f.bytes).sum();
            format!(
                "{} found, {}{} of it ticked. Everything is measured in space on the disk.",
                fmt_size(all),
                fmt_size(bytes),
                if more { " or more" } else { "" }
            )
        };
        let (mut clean, mut again) = (false, false);
        Self::page_header(ui, "Clean up junk", &subtitle, |ui| {
            let label = if ids.is_empty() {
                "Clean".to_string()
            } else {
                format!("Clean {}", fmt_size(bytes))
            };
            if widgets::primary_button(ui, &Icon::BROOM.with(&label), !ids.is_empty()).clicked() {
                clean = true;
            }
            if widgets::ghost_button(ui, &Icon::REFRESH.with("Scan again")).clicked() {
                again = true;
            }
        });
        if report.found.is_empty() {
            widgets::empty_state(
                ui,
                Icon::DONE,
                p.good,
                "No junk found",
                "There is nothing here worth cleaning. Items newer than your minimum age are not counted.",
            );
        } else {
            widgets::banner(ui, Icon::LOCK, p.good, KEPT, None);
            ui.add_space(2.0);
            let mut toggled = None;
            let mut show = None;
            let mut open_settings = false;
            let mut area = egui::ScrollArea::vertical();
            if self.junk.show_end {
                area = area.vertical_scroll_offset(1000.0);
            }
            area.id_salt("junk-groups")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for group in Group::ALL {
                        let rows: Vec<&Found> = report
                            .found
                            .iter()
                            .filter(|f| f.rule.group == group)
                            .collect();
                        if rows.is_empty() {
                            continue;
                        }
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            widgets::section(ui, group.label());
                            let known: u64 = rows.iter().map(|f| f.bytes).sum();
                            ui.label(RichText::new(fmt_size(known)).size(13.0).color(p.muted));
                            if group == Group::System && !self.elevated {
                                ui.label(
                                    RichText::new(
                                        "Only when you tick them. Windows asks for your permission once.",
                                    )
                                    .size(12.5)
                                    .color(p.faint),
                                );
                            }
                        });
                        Frame::new()
                            .fill(p.card)
                            .stroke(Stroke::new(1.0_f32, p.border))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(Margin::same(6))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 0.0;
                                for f in rows {
                                    match self.junk_row(ui, f) {
                                        Some(RowClick::Toggle) => toggled = Some(f.rule),
                                        Some(RowClick::Files) => show = Some(f.rule.id),
                                        Some(RowClick::Windows) => open_settings = true,
                                        None => {}
                                    }
                                }
                            });
                    }
                    ui.add_space(10.0);
                });
            if let Some(rule) = toggled {
                let on = !self.settings.clean_ticked(rule);
                self.settings.set_clean_ticked(rule, on);
                self.save_junk_settings();
            }
            if let Some(id) = show {
                self.show_junk_files(id);
            }
            if open_settings {
                if let Err(e) = sys::open_path("ms-settings:storagesense") {
                    self.toast(e, !self.demo);
                }
            }
        }
        if again {
            self.start_junk_scan(ui.ctx());
        }
        if clean {
            self.junk.confirm = true;
        }
    }

    fn junk_row(&self, ui: &mut Ui, f: &Found) -> Option<RowClick> {
        let p = pal(ui);
        let rule = f.rule;
        let ready = f.ready();
        let on = ready && self.settings.clean_ticked(rule);
        let mut click = None;
        let width = ui.available_width();
        let (rect, resp) = ui.allocate_exact_size(vec2(width, ROW_H), Sense::click());
        if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), p.hover);
        }
        if ready {
            widgets::paint_checkbox(
                ui,
                Rect::from_min_size(rect.min + vec2(10.0, 0.0), vec2(24.0, ROW_H)),
                Some(on),
                resp.hovered(),
            );
        } else {
            let icon = if rule.cleanable() {
                Icon::WARNING
            } else {
                Icon::INFO
            };
            ui.painter().text(
                pos2(rect.left() + 22.0, rect.center().y),
                egui::Align2::CENTER_CENTER,
                icon.glyph(),
                regular(15.0),
                p.warn,
            );
        }
        // Right side, from the edge inwards: button, size, files.
        let button = Rect::from_min_size(
            pos2(rect.right() - 128.0, rect.center().y - 16.0),
            vec2(120.0, 32.0),
        );
        let (label, what) = if rule.act == Act::OpenWindowsSettings {
            ("Open Settings", RowClick::Windows)
        } else {
            ("Show files", RowClick::Files)
        };
        let has_button = rule.act == Act::OpenWindowsSettings || !f.roots.is_empty();
        if has_button {
            let b = egui::Button::new(RichText::new(label).size(13.0).color(p.text))
                .fill(Color32::TRANSPARENT)
                .stroke(Stroke::new(1.0_f32, p.border))
                .corner_radius(CornerRadius::same(8));
            // A child, so that the button does not move the next row up.
            let mut at = ui.new_child(egui::UiBuilder::new().max_rect(button));
            if at.put(button, b).clicked() {
                click = Some(what);
            }
        }
        let size = Rect::from_min_max(
            pos2(button.left() - 156.0, rect.top()),
            pos2(button.left() - 16.0, rect.bottom()),
        );
        let known = !f.unseen || f.bytes > 0;
        widgets::text_in_right(
            ui,
            size,
            &size_text(f),
            if known { semibold(14.0) } else { regular(12.5) },
            if known { p.text } else { p.faint },
        );
        let files = Rect::from_min_max(
            pos2(size.left() - 96.0, rect.top()),
            pos2(size.left() - 4.0, rect.bottom()),
        );
        if f.files > 0 {
            let text = if rule.act == Act::EmptyRecycleBin {
                format!("{} items", fmt_count(f.files))
            } else {
                files_text(f.files)
            };
            widgets::text_in_right(ui, files, &text, regular(12.5), p.muted);
        }
        // Name, level, and one line about it.
        let x = rect.left() + 46.0;
        let text_w = files.left() - x - 12.0;
        let line = |y: f32, h: f32, w: f32| {
            Rect::from_min_size(pos2(x, rect.top() + y), vec2(w.max(40.0), h))
        };
        let (used, _) = widgets::name_in(
            ui,
            line(8.0, 20.0, text_w - 110.0),
            rule.name,
            semibold(14.5),
            if ready { p.text } else { p.muted },
        );
        widgets::paint_badge(
            ui,
            line(8.0, 20.0, 100.0).translate(vec2(used + 10.0, 0.0)),
            rule.level.label(),
            level_color(&p, rule.level),
        );
        let blocked = block_text(f);
        widgets::text_in(
            ui,
            line(29.0, 18.0, text_w),
            blocked.as_deref().unwrap_or(rule.what),
            regular(12.5),
            if blocked.is_some() { p.warn } else { p.muted },
        );
        let resp = resp.on_hover_ui(|ui| {
            ui.set_max_width(420.0);
            ui.label(RichText::new(rule.name).font(semibold(14.0)));
            ui.label(rule.what);
            ui.label(RichText::new(format!("Afterwards: {}", rule.after)).color(p.muted));
        });
        if resp.clicked() && ready && click.is_none() {
            click = Some(RowClick::Toggle);
        }
        resp.context_menu(|ui| {
            if ready {
                let text = if on { "Untick" } else { "Tick" };
                if ui.button(text).clicked() {
                    click = Some(RowClick::Toggle);
                    ui.close_menu();
                }
            }
            if ui
                .add_enabled(!f.roots.is_empty(), egui::Button::new("Show files"))
                .clicked()
            {
                click = Some(RowClick::Files);
                ui.close_menu();
            }
        });
        click
    }

    pub(super) fn show_junk_files(&mut self, id: &'static str) {
        if let Some(f) = self.junk.report.as_ref().and_then(|r| r.get(id)) {
            self.junk.files = Some(FileList {
                id,
                rows: f.largest(MAX_FILES),
            });
        }
    }

    // ----------------------------------------------------------------------------------
    // Afterwards
    // ----------------------------------------------------------------------------------

    fn junk_done(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let Some(outcome) = self.junk.outcome.take() else {
            self.junk.step = Step::Start;
            return;
        };
        let mut again = false;
        let subtitle = if outcome.stopped {
            "Stopped. What was deleted until then is counted here."
        } else {
            "Finished. The numbers are what was really deleted."
        };
        Self::page_header(ui, "Clean up junk", subtitle, |ui| {
            if widgets::ghost_button(ui, &Icon::REFRESH.with("Scan again")).clicked() {
                again = true;
            }
        });
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                widgets::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (rect, _) = ui.allocate_exact_size(vec2(60.0, 60.0), Sense::hover());
                        ui.painter()
                            .circle_filled(rect.center(), 30.0, p.good.gamma_multiply(0.14));
                        ui.painter().text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            Icon::DONE.glyph(),
                            regular(26.0),
                            p.good,
                        );
                        ui.add_space(6.0);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.label(
                                RichText::new(format!("{} freed", fmt_size(outcome.freed())))
                                    .font(semibold(26.0)),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "{} deleted. Sign-ins, history, passwords and open tabs were not touched.",
                                    files_text(outcome.files())
                                ))
                                .color(p.muted),
                            );
                        });
                    });
                });
                for text in &self.junk.problems {
                    ui.add_space(4.0);
                    widgets::banner(ui, Icon::WARNING, p.warn, text, None);
                }
                ui.add_space(6.0);
                widgets::section(ui, "What was cleaned");
                widgets::card(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    for r in &outcome.rules {
                        let name = junk::rule(&r.id).map_or(r.id.as_str(), |r| r.name);
                        ui.allocate_ui_with_layout(
                            vec2(ui.available_width(), 22.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.label(name);
                                if let Some(note) = &r.note {
                                    ui.label(RichText::new(note).size(12.5).color(p.warn));
                                }
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(RichText::new(fmt_size(r.freed)).font(semibold(14.0)));
                                    ui.label(
                                        RichText::new(files_text(r.files)).size(12.5).color(p.muted),
                                    );
                                });
                            },
                        );
                    }
                });
                let skipped = outcome.skipped();
                if !skipped.is_empty() {
                    ui.add_space(6.0);
                    widgets::section(ui, "What was left, and why");
                    widgets::card(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 5.0;
                        for s in &skipped {
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!(
                                        "{} {}",
                                        fmt_count(s.count),
                                        if s.count == 1 { "item" } else { "items" }
                                    ))
                                    .font(semibold(14.0)),
                                );
                                ui.label(s.reason.text());
                                ui.label(RichText::new(fmt_size(s.bytes)).color(p.muted));
                            });
                        }
                        let samples: Vec<&(Reason, String)> =
                            outcome.rules.iter().flat_map(|r| &r.samples).collect();
                        if !samples.is_empty() {
                            egui::CollapsingHeader::new(
                                RichText::new("Show them").size(13.0).color(p.muted),
                            )
                            .default_open(samples.len() <= 5)
                            .show(ui, |ui| {
                                for (reason, path) in samples.iter().take(200) {
                                    widgets::path_label(ui, path, 12.5, false, p.text)
                                        .on_hover_text(reason.text());
                                }
                            });
                        }
                    });
                }
                self.junk_history_ui(ui);
                ui.add_space(10.0);
            });
        self.junk.outcome = Some(outcome);
        if again {
            self.start_junk_scan(ui.ctx());
        }
    }

    // ----------------------------------------------------------------------------------
    // Dialogs
    // ----------------------------------------------------------------------------------

    pub(super) fn junk_dialogs(&mut self, ctx: &egui::Context) {
        if self.tab != Tab::Cleanup || self.junk.step != Step::Result {
            return;
        }
        if self.junk.confirm {
            self.junk_confirm(ctx);
        } else if self.junk.files.is_some() {
            self.junk_files(ctx);
        }
    }

    fn junk_confirm(&mut self, ctx: &egui::Context) {
        let p = pal_ctx(ctx);
        let Some(report) = self.junk.report.clone() else {
            return;
        };
        let ids = self.junk_ids(&report);
        let rows: Vec<&Found> = report
            .found
            .iter()
            .filter(|f| ids.contains(&f.rule.id))
            .collect();
        let bytes: u64 = rows.iter().map(|f| f.bytes).sum();
        let files: u64 = rows.iter().map(|f| f.files).sum();
        let mut decision = None;
        let modal = egui::Modal::new(egui::Id::new("junk-confirm"))
            .frame(dialog_frame(&p))
            .show(ctx, |ui| {
                ui.set_width(560.0);
                ui.label(
                    RichText::new(format!("Delete {} of junk for good?", fmt_size(bytes)))
                        .font(semibold(19.0)),
                );
                ui.label(
                    RichText::new(
                        "It does not go to the Recycle Bin, because that would free no space. \
                         Files that are in use or changed since the scan stay.",
                    )
                    .color(p.muted),
                );
                ui.add_space(6.0);
                Frame::new()
                    .fill(p.bg)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        egui::ScrollArea::vertical()
                            .max_height(260.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 4.0;
                                for f in &rows {
                                    ui.allocate_ui_with_layout(
                                        vec2(ui.available_width(), 20.0),
                                        Layout::left_to_right(Align::Center),
                                        |ui| {
                                            ui.label(f.rule.name);
                                            ui.with_layout(
                                                Layout::right_to_left(Align::Center),
                                                |ui| {
                                                    ui.add_space(12.0);
                                                    ui.label(
                                                        RichText::new(size_text(f)).color(p.muted),
                                                    );
                                                },
                                            );
                                        },
                                    );
                                }
                            });
                        widgets::divider(ui);
                        ui.label(
                            RichText::new(format!("{} · {}", fmt_size(bytes), files_text(files)))
                                .font(semibold(14.0)),
                        );
                    });
                if ids.contains(&"recycle-bin") {
                    ui.label(
                        RichText::new(
                            "The Recycle Bin is ticked: what is in it cannot be brought back afterwards.",
                        )
                        .color(p.warn),
                    );
                }
                if !self.elevated && rows.iter().any(|f| f.rule.admin) {
                    ui.label(
                        RichText::new("Windows will ask once for administrator rights.")
                            .color(p.muted),
                    );
                }
                ui.label(RichText::new(KEPT).size(12.5).color(p.good));
                ui.add_space(8.0);
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), 36.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        if widgets::danger_button(ui, "Delete for good", !rows.is_empty()).clicked()
                        {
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
        if let Some(yes) = decision {
            self.junk.confirm = false;
            if yes {
                self.start_cleaning(ctx);
            }
        }
    }

    fn junk_files(&mut self, ctx: &egui::Context) {
        let p = pal_ctx(ctx);
        let Some(list) = self.junk.files.take() else {
            return;
        };
        let Some(report) = self.junk.report.clone() else {
            return;
        };
        let Some(f) = report.get(list.id) else { return };
        let mut close = false;
        let mut exclude: Option<String> = None;
        let mut action: Option<(FileAction, String)> = None;
        let height = (ctx.screen_rect().height() - 330.0).max(200.0);
        let modal = egui::Modal::new(egui::Id::new("junk-files"))
            .frame(dialog_frame(&p))
            .show(ctx, |ui| {
                ui.set_width(820.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(f.rule.name).font(semibold(19.0)));
                    widgets::badge(ui, f.rule.level.label(), level_color(&p, f.rule.level));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(
                            RichText::new(format!("{} · {}", size_text(f), files_text(f.files)))
                                .font(semibold(14.0)),
                        );
                    });
                });
                ui.label(f.rule.what);
                ui.label(RichText::new(format!("Afterwards: {}", f.rule.after)).color(p.muted));
                let left: Vec<String> = f
                    .skipped
                    .iter()
                    .map(|s| format!("{} {}", fmt_count(s.count), s.reason.text()))
                    .collect();
                if !left.is_empty() {
                    ui.label(
                        RichText::new(format!("Not in this list: {}.", left.join(", ")))
                            .size(12.5)
                            .color(p.faint),
                    );
                }
                ui.add_space(4.0);
                Frame::new()
                    .fill(p.bg)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(6))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        egui::ScrollArea::vertical()
                            .max_height(height)
                            .auto_shrink([false, true])
                            .show_rows(ui, FILE_ROW_H, list.rows.len(), |ui, range| {
                                for &(r, n) in &list.rows[range] {
                                    file_row(ui, &f.roots[r], n, &mut exclude, &mut action);
                                }
                            });
                    });
                ui.add_space(6.0);
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), 36.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        if widgets::primary_button(ui, "Close", true).clicked() {
                            close = true;
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            let more = (f.files + f.folders).saturating_sub(MAX_FILES as u64);
                            let text = if more > 0 {
                                format!(
                                    "The largest {} are listed. Right-click a file to exclude it.",
                                    fmt_count(MAX_FILES as u64)
                                )
                            } else {
                                "Right-click a file to exclude it.".to_string()
                            };
                            ui.label(RichText::new(text).size(12.5).color(p.muted));
                        });
                    },
                );
            });
        if !(close || modal.should_close()) {
            self.junk.files = Some(list);
        }
        if let Some((what, path)) = action {
            let result = match what {
                FileAction::Reveal => sys::reveal_in_explorer(&path),
                FileAction::Copy => {
                    ctx.copy_text(path);
                    self.toast("Path copied.", false);
                    Ok(())
                }
            };
            if let Err(e) = result {
                self.toast(e, !self.demo);
            }
        }
        if let Some(what) = exclude {
            self.exclude(ctx, what);
        }
    }

    // ----------------------------------------------------------------------------------
    // The way in from the start page, and the settings
    // ----------------------------------------------------------------------------------

    /// The card on the Drives page that leads here.
    pub(super) fn junk_card(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        let reminder = self.junk_reminder();
        let mut go = false;
        Frame::new()
            .fill(p.accent.gamma_multiply(0.08))
            .stroke(Stroke::new(1.0_f32, p.accent.gamma_multiply(0.45)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(16, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), 40.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        if widgets::primary_button(ui, &Icon::BROOM.with("Find junk"), true).clicked()
                        {
                            go = true;
                        }
                        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                            ui.label(RichText::new(Icon::BROOM.glyph()).size(22.0).color(p.accent));
                            ui.add_space(4.0);
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.label(RichText::new("Clean up junk").font(semibold(15.5)));
                                let text = reminder.as_deref().unwrap_or(
                                    "Temporary files, crash reports and caches. Sign-ins, history and passwords are never touched.",
                                );
                                ui.add(
                                    egui::Label::new(RichText::new(text).size(13.0).color(
                                        if reminder.is_some() { p.warn } else { p.muted },
                                    ))
                                    .truncate(),
                                );
                            });
                        });
                    },
                );
            });
        ui.add_space(4.0);
        if go {
            self.start_junk_scan(ui.ctx());
        }
    }

    /// The exclusion list in the settings. Returns whether it changed.
    pub(super) fn exclusions_ui(&mut self, ui: &mut Ui) -> bool {
        let p = pal(ui);
        let mut changed = false;
        ui.label(RichText::new("Never clean these").font(regular(14.5)));
        ui.label(
            RichText::new(
                "Folders (with all they contain), files, or patterns such as *.log or C:\\Tools\\*\\cache.",
            )
            .size(12.5)
            .color(p.muted),
        );
        let mut remove = None;
        for (i, e) in self.settings.clean_exclude.iter().enumerate() {
            ui.horizontal(|ui| {
                if widgets::icon_button(ui, Icon::CLOSE, "Remove from the list").clicked() {
                    remove = Some(i);
                }
                widgets::path_label(ui, e, 13.5, false, p.text);
            });
        }
        if let Some(i) = remove {
            self.settings.clean_exclude.remove(i);
            changed = true;
        }
        ui.horizontal(|ui| {
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.junk.new_exclusion)
                    .hint_text(RichText::new("Folder, file or pattern").color(p.faint))
                    .desired_width(380.0)
                    .margin(Margin::symmetric(10, 8)),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let text = self.junk.new_exclusion.trim().trim_matches('"').to_string();
            // "*" alone would switch the whole cleaner off without a word.
            let useful = text
                .chars()
                .any(|c| !matches!(c, '*' | '?' | '.' | '\\' | ' '));
            let add = widgets::ghost_button_enabled(ui, "Add", useful).clicked();
            if (add || enter) && useful {
                if !self.settings.clean_exclude.contains(&text) {
                    self.settings.clean_exclude.push(text);
                    changed = true;
                }
                self.junk.new_exclusion.clear();
            }
            if widgets::ghost_button(ui, &Icon::FOLDER_OPEN.with("Choose a folder")).clicked()
                && !self.demo
            {
                let (tx, c) = (self.tx.clone(), ui.ctx().clone());
                std::thread::spawn(move || {
                    let picked = rfd::FileDialog::new()
                        .set_title("Never clean this folder")
                        .pick_folder();
                    if let Some(p) = picked {
                        let _ = tx.send(Msg::Exclude(p.to_string_lossy().into_owned()));
                    }
                    c.request_repaint();
                });
            }
        });
        changed
    }
}

#[derive(Clone, Copy)]
enum RowClick {
    Toggle,
    Files,
    Windows,
}

#[derive(Clone, Copy)]
enum FileAction {
    Reveal,
    Copy,
}

fn dialog_frame(p: &Palette) -> Frame {
    Frame::new()
        .fill(p.card)
        .stroke(Stroke::new(1.0_f32, p.border))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(Margin::same(22))
}

fn file_row(
    ui: &mut Ui,
    root: &Root,
    node: usize,
    exclude: &mut Option<String>,
    action: &mut Option<(FileAction, String)>,
) {
    let p = pal(ui);
    let n = &root.nodes[node];
    let path = root.node_path(node);
    let (folder, name) = path.rsplit_once('\\').unwrap_or(("", &path));
    let (rect, resp) =
        ui.allocate_exact_size(vec2(ui.available_width(), FILE_ROW_H), Sense::click());
    if resp.hovered() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(7), p.hover);
    }
    let w = rect.width() - 130.0;
    let line = |y: f32| Rect::from_min_size(rect.min + vec2(10.0, y), vec2(w, 18.0));
    widgets::text_in(ui, line(3.0), name, semibold(13.0), p.text);
    widgets::text_in(ui, line(20.0), folder, regular(11.5), p.muted);
    let size = if n.dir {
        "empty folder".to_string()
    } else {
        fmt_size(n.alloc)
    };
    widgets::text_in_right(
        ui,
        Rect::from_min_max(
            pos2(rect.right() - 116.0, rect.top()),
            rect.max - vec2(12.0, 0.0),
        ),
        &size,
        regular(13.0),
        p.text,
    );
    resp.context_menu(|ui| {
        if ui
            .button(Icon::FOLDER_OPEN.with("Show in Explorer"))
            .clicked()
        {
            *action = Some((FileAction::Reveal, path.clone()));
            ui.close_menu();
        }
        if ui.button(Icon::COPY.with("Copy path")).clicked() {
            *action = Some((FileAction::Copy, path.clone()));
            ui.close_menu();
        }
        ui.separator();
        if ui.button(Icon::LOCK.with("Never clean this")).clicked() {
            *exclude = Some(path.clone());
            ui.close_menu();
        }
        if ui
            .button(Icon::LOCK.with("Never clean this folder"))
            .clicked()
        {
            *exclude = Some(folder.to_string());
            ui.close_menu();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_reasons_are_said_honestly() {
        let r = demo::report();
        let f = |id| r.get(id).unwrap();
        assert_eq!(size_text(f("windows-temp")), "Size not known yet");
        assert!(!size_text(f("chrome")).contains("more"));
        assert!(block_text(f("edge")).unwrap().contains("Close it"));
        assert!(block_text(f("chrome")).is_none());
        let mut seen = f("chrome").clone();
        seen.unseen = true;
        assert!(size_text(&seen).ends_with("or more"));
        assert_eq!(files_text(1), "1 file");
        assert!(KEPT.contains("sign-ins") && KEPT.contains("address bar"));
        // No row promises speed or scares.
        for r in RULES {
            for text in [r.what, r.after] {
                let t = text.to_lowercase();
                for word in [
                    "faster pc",
                    "boost",
                    "optimize",
                    "danger",
                    "critical",
                    "error!",
                ] {
                    assert!(!t.contains(word), "{}: {word}", r.id);
                }
            }
        }
    }
}
