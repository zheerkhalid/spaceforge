//! The Settings tab.

use super::app::App;
use super::theme::{self, pal, regular, semibold, Icon};
use super::widgets;
use crate::settings::ThemeChoice;
use crate::shellmenu;
use eframe::egui::{self, vec2, Align, Layout, RichText, Ui};

/// One line of a settings card: title and explanation on the left, the control on the right.
fn row(ui: &mut Ui, title: &str, text: &str, control: impl FnOnce(&mut Ui)) {
    let p = pal(ui);
    ui.allocate_ui_with_layout(
        vec2(ui.available_width(), 46.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(RichText::new(title).font(regular(14.5)));
                ui.label(RichText::new(text).size(12.5).color(p.muted));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), control);
        },
    );
}

const SHORTCUTS: [(&str, &str); 14] = [
    ("Ctrl+F", "Search files and folders"),
    ("Ctrl+1 … Ctrl+9", "Switch between the pages"),
    (
        "Drag and drop",
        "Drop a folder or drive on the window to scan it",
    ),
    (
        "F5",
        "Refresh the selected folder, or scan everything again",
    ),
    (
        "Arrow keys",
        "Move through the folder tree, open and close folders",
    ),
    ("Enter", "Show the selected item in Explorer"),
    ("Backspace", "Go up one folder (focus and treemap zoom)"),
    ("Ctrl or Shift+click", "Select several entries in a list"),
    ("Delete", "Delete what is selected (asks first)"),
    ("Shift+Delete", "Delete permanently (asks first)"),
    ("Ctrl+C", "Copy the path of the selected item"),
    (
        "Double-click",
        "Open a folder in the tree, zoom into it in the treemap",
    ),
    ("Right-click", "Actions for a file or folder"),
    (
        "Esc",
        "Close a dialog, clear the highlight or the selection",
    ),
];

impl App {
    fn save_settings(&mut self) {
        if !self.demo {
            if let Err(e) = self.settings.save(&self.app_dir) {
                self.toast(e, true);
            }
        }
    }

    pub(super) fn settings_ui(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        Self::page_header(
            ui,
            "Settings",
            "How SpaceForge scans, what it shows and how it deletes.",
            |_| {},
        );
        let mut changed = false;
        let mut area = egui::ScrollArea::vertical();
        if self.junk.show_end {
            area = area.vertical_scroll_offset(720.0);
        }
        area.auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(860.0);

                widgets::section(ui, "Appearance");
                widgets::card(ui, |ui| {
                    row(ui, "Theme", "Dark, light, or whatever Windows uses.", |ui| {
                        let current = match self.settings.theme {
                            ThemeChoice::Dark => 0,
                            ThemeChoice::Light => 1,
                            ThemeChoice::System => 2,
                        };
                        if let Some(i) = widgets::segmented(ui, &["Dark", "Light", "System"], current)
                        {
                            self.settings.theme =
                                [ThemeChoice::Dark, ThemeChoice::Light, ThemeChoice::System][i];
                            theme::apply_choice(ui.ctx(), self.settings.theme);
                            changed = true;
                        }
                    });
                    row(
                        ui,
                        "Sizes",
                        "Rank and draw by the size of the data, or by the space it takes on the disk.",
                        |ui| {
                            if let Some(i) = widgets::segmented(
                                ui,
                                &["Size", "Size on disk"],
                                self.settings.by_alloc as usize,
                            ) {
                                self.settings.by_alloc = i == 1;
                                self.tree_rows_dirty = true;
                                self.search.dirty = true;
                                changed = true;
                            }
                        },
                    );
                    row(
                        ui,
                        "Treemap below the folder tree",
                        "Show both at once on the Folders page.",
                        |ui| {
                            if widgets::toggle(ui, self.settings.treemap_pane, true).clicked() {
                                self.settings.treemap_pane = !self.settings.treemap_pane;
                                changed = true;
                            }
                        },
                    );
                    row(
                        ui,
                        "Free space in the treemap",
                        "Draw the drive's free space as a block when a whole drive is shown.",
                        |ui| {
                            if widgets::toggle(ui, self.settings.treemap_free_space, true).clicked()
                            {
                                self.settings.treemap_free_space =
                                    !self.settings.treemap_free_space;
                                changed = true;
                            }
                        },
                    );
                    row(
                        ui,
                        "Length of the lists",
                        "How many entries the Largest, Oldest and Newest lists hold.",
                        |ui| {
                            let choices = [50usize, 100, 200, 500, 1000];
                            egui::ComboBox::from_id_salt("top-n")
                                .width(90.0)
                                .selected_text(self.settings.top_n.to_string())
                                .show_ui(ui, |ui| {
                                    for c in choices {
                                        if ui
                                            .selectable_value(
                                                &mut self.settings.top_n,
                                                c,
                                                c.to_string(),
                                            )
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    }
                                });
                        },
                    );
                });

                ui.add_space(8.0);
                widgets::section(ui, "Scanning");
                widgets::card(ui, |ui| {
                    let state = if self.elevated {
                        "Reads the NTFS file table directly: a whole drive in seconds."
                    } else {
                        "Needs administrator rights; without them drives are scanned folder by folder."
                    };
                    row(ui, "Fast scan for NTFS drives", state, |ui| {
                        if widgets::toggle(ui, self.settings.use_mft, true).clicked() {
                            self.settings.use_mft = !self.settings.use_mft;
                            changed = true;
                        }
                        if !self.elevated
                            && widgets::ghost_button(ui, "Restart as administrator").clicked()
                        {
                            self.restart_elevated(ui.ctx());
                        }
                    });
                    row(
                        ui,
                        "Remember each scan",
                        "Keeps the last two scans of every drive or folder as automatic snapshots, to show what grew since last time.",
                        |ui| {
                            if widgets::toggle(ui, self.settings.auto_snapshots, true).clicked() {
                                self.settings.auto_snapshots = !self.settings.auto_snapshots;
                                changed = true;
                            }
                        },
                    );
                    row(
                        ui,
                        "Look up file owners",
                        "Lets you search by owner. Makes folder-by-folder scans noticeably slower.",
                        |ui| {
                            if widgets::toggle(ui, self.settings.owners, true).clicked() {
                                self.settings.owners = !self.settings.owners;
                                changed = true;
                            }
                        },
                    );
                    row(
                        ui,
                        "Scan threads",
                        "For folder-by-folder scans. Automatic suits SSDs; use 1 or 2 for hard disks.",
                        |ui| {
                            let label = |n: usize| {
                                if n == 0 {
                                    "Automatic".to_string()
                                } else {
                                    n.to_string()
                                }
                            };
                            egui::ComboBox::from_id_salt("threads")
                                .width(110.0)
                                .selected_text(label(self.settings.threads))
                                .show_ui(ui, |ui| {
                                    for c in [0usize, 1, 2, 4, 8, 16] {
                                        if ui
                                            .selectable_value(&mut self.settings.threads, c, label(c))
                                            .changed()
                                        {
                                            changed = true;
                                        }
                                    }
                                });
                        },
                    );
                });

                ui.add_space(8.0);
                widgets::section(ui, "Deleting");
                widgets::card(ui, |ui| {
                    row(
                        ui,
                        "Use the Recycle Bin",
                        "The Delete key moves items to the Recycle Bin. SpaceForge always asks before it deletes anything.",
                        |ui| {
                            if widgets::toggle(ui, self.settings.recycle, true).clicked() {
                                self.settings.recycle = !self.settings.recycle;
                                changed = true;
                            }
                        },
                    );
                });

                ui.add_space(8.0);
                widgets::section(ui, "Junk cleaning");
                widgets::card(ui, |ui| {
                    let mut again = false;
                    row(
                        ui,
                        "Minimum age of temporary files",
                        "Newer ones are left alone. Caches do not depend on it.",
                        |ui| {
                            let text = |d: u32| {
                                if d == 1 {
                                    "1 day".to_string()
                                } else {
                                    format!("{d} days")
                                }
                            };
                            egui::ComboBox::from_id_salt("junk-age")
                                .width(110.0)
                                .selected_text(text(self.settings.clean_min_age))
                                .show_ui(ui, |ui| {
                                    for d in [1u32, 3, 7, 14, 30, 90] {
                                        let age = &mut self.settings.clean_min_age;
                                        again |= ui.selectable_value(age, d, text(d)).changed();
                                    }
                                });
                        },
                    );
                    row(
                        ui,
                        "Remind me to clean",
                        "Shown on the Drives page when it is time. Nothing is cleaned by itself.",
                        |ui| {
                            let text = |d: u32| match d {
                                0 => "Never".to_string(),
                                7 => "Every week".to_string(),
                                30 => "Every month".to_string(),
                                90 => "Every 3 months".to_string(),
                                d => format!("Every {d} days"),
                            };
                            egui::ComboBox::from_id_salt("junk-remind")
                                .width(130.0)
                                .selected_text(text(self.settings.clean_remind_days))
                                .show_ui(ui, |ui| {
                                    for d in [0u32, 7, 30, 90] {
                                        let days = &mut self.settings.clean_remind_days;
                                        if ui.selectable_value(days, d, text(d)).changed() {
                                            self.settings.clean_remind_since = self.now;
                                            changed = true;
                                        }
                                    }
                                });
                        },
                    );
                    again |= self.exclusions_ui(ui);
                    if again {
                        changed = true;
                        self.forget_junk();
                    }
                });

                ui.add_space(8.0);
                widgets::section(ui, "Explorer");
                widgets::card(ui, |ui| {
                    row(
                        ui,
                        "\"Analyze with SpaceForge\" in the folder menu",
                        "Adds an entry to the right-click menu of folders and drives, for your account only.",
                        |ui| {
                            if widgets::toggle(ui, self.menu_registered, true).clicked() {
                                let result = if self.menu_registered {
                                    shellmenu::unregister()
                                } else {
                                    shellmenu::register()
                                };
                                match result {
                                    Ok(()) => {
                                        self.menu_registered = !self.menu_registered;
                                        let text = if self.menu_registered {
                                            "The menu entry was added."
                                        } else {
                                            "The menu entry was removed."
                                        };
                                        self.toast(text, false);
                                    }
                                    Err(e) => self.toast(e, !self.demo),
                                }
                            }
                        },
                    );
                });

                ui.add_space(8.0);
                widgets::section(ui, "Keyboard and mouse");
                widgets::card(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    for (keys, what) in SHORTCUTS {
                        ui.allocate_ui_with_layout(
                            vec2(ui.available_width(), 22.0),
                            Layout::left_to_right(Align::Center),
                            |ui| {
                                ui.allocate_ui_with_layout(
                                    vec2(170.0, 22.0),
                                    Layout::left_to_right(Align::Center),
                                    |ui| {
                                        ui.label(RichText::new(keys).font(semibold(13.0)).color(p.accent));
                                    },
                                );
                                ui.label(RichText::new(what).color(p.text));
                            },
                        );
                    }
                });

                ui.add_space(8.0);
                widgets::section(ui, "About");
                widgets::card(ui, |ui| {
                    row(
                        ui,
                        &format!("SpaceForge {}", env!("CARGO_PKG_VERSION")),
                        "Developed by Zheer Khalid (zheer.dev). Free and open source under the MIT License.",
                        |ui| {
                            if widgets::ghost_button(ui, &Icon::INFO.with("About")).clicked() {
                                self.about_open = true;
                            }
                        },
                    );
                });
                ui.add_space(16.0);
            });
        if changed {
            self.save_settings();
        }
    }
}
