//! Application state, background work plumbing and the window frame
//! (header, navigation rail, dialogs, toasts).

use super::bidi;
use super::cleanup_view::{CleanupKey, CleanupState};
use super::junk_view::JunkState;
use super::theme::{self, pal, pal_ctx, regular, semibold, Icon};
use super::treemap_view::TreemapView;
use super::widgets;
use crate::analysis::{self, Bucket, CategoryStat, ExtStat, OwnerStat, SearchResult};
use crate::cleanup::Suggestions;
use crate::drives::{self, Drive};
use crate::history::{self, Baseline};
use crate::remove::{Problem, Target};
use crate::scan::{self, Method, Progress, ScanOptions};
use crate::settings::Settings;
use crate::snapshot::{Diff, SnapshotMeta};
use crate::tree::{flags, NodeId, Tree, ROOT};
use crate::util::{fmt_count, fmt_date, fmt_size, normalize_root, now_unix};
use crate::{demo, sys};
use eframe::egui::{
    self, vec2, Align, Align2, Color32, CornerRadius, Frame, Key, Layout, Margin, Rect, RichText,
    Sense, Stroke, TextureHandle, Ui,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, RwLock};
use std::time::Instant;

/// How the app was started.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Show invented data and never touch the system.
    pub demo: bool,
    /// Render one frame of the chosen view to this PNG, then exit.
    pub screenshot: Option<PathBuf>,
    /// Which tab / dialog to open first (see `apply_view`).
    pub view: Option<String>,
    /// Force the light theme (for screenshots).
    pub light: bool,
    /// Drives or folders to scan right away (Explorer menu, command line).
    pub paths: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tab {
    Drives,
    Tree,
    Treemap,
    Types,
    Largest,
    Age,
    Search,
    Compare,
    Cleanup,
    Settings,
}

impl Tab {
    /// Pages with a list in which several entries can be selected.
    pub fn has_list(self) -> bool {
        matches!(self, Tab::Largest | Tab::Age | Tab::Search)
    }
}

/// How a scan differs from the scan of the same place before it (taken
/// from the automatic snapshot of that earlier scan).
#[derive(Clone, Debug, PartialEq)]
pub struct Since {
    /// The snapshot of the earlier scan.
    pub snapshot: PathBuf,
    /// When the earlier scan was made, Unix seconds.
    pub created: i64,
    /// Growth in bytes (negative when it shrank).
    pub size: i64,
    pub files: i64,
}

impl Since {
    /// "grew by 3.2 GB since 2026-11-17".
    pub fn sentence(&self, utc_offset: i64) -> String {
        let when = fmt_date(self.created, utc_offset);
        let amount = fmt_size(self.size.unsigned_abs());
        match self.size {
            d if d > 0 => format!("grew by {amount} since {when}"),
            d if d < 0 => format!("shrank by {amount} since {when}"),
            _ => format!("same size as on {when}"),
        }
    }
}

/// What a file dropped on the window is good for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Dropped {
    /// A folder or drive: scan it.
    Scan(String),
    /// A snapshot file: open it on the Compare page.
    Snapshot(PathBuf),
    /// Anything else.
    Other,
}

impl Dropped {
    pub fn classify(path: &Path, is_dir: bool) -> Dropped {
        if is_dir {
            return Dropped::Scan(path.to_string_lossy().into_owned());
        }
        let is_snapshot = path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(crate::snapshot::EXTENSION));
        if is_snapshot {
            Dropped::Snapshot(path.to_path_buf())
        } else {
            Dropped::Other
        }
    }
}

/// What is known about one finished scan (one scan root).
#[derive(Clone, Debug)]
pub struct ScanInfo {
    pub path: String,
    pub method: Method,
    pub elapsed_ms: u64,
    pub denied: u32,
    pub note: String,
    pub files: u64,
    pub dirs: u64,
    pub size: u64,
    pub alloc: u64,
    /// The volume that was scanned: a delete is refused on any other.
    pub volume: Option<u32>,
    /// The change since the scan before, once it is known.
    pub since: Option<Since>,
}

/// A scan that is still running.
pub struct ScanJob {
    pub path: String,
    pub progress: Arc<Progress>,
    pub started: Instant,
    /// Set when this job refreshes one folder inside an existing scan.
    pub refresh_of: Option<NodeId>,
}

/// Everything the list views show, computed on a worker thread.
pub struct Report {
    pub exts: Vec<ExtStat>,
    pub cats: Vec<CategoryStat>,
    pub owners: Vec<OwnerStat>,
    pub largest_files: Vec<NodeId>,
    pub largest_dirs: Vec<NodeId>,
    pub oldest: Vec<NodeId>,
    pub newest: Vec<NodeId>,
    pub age: Vec<Bucket>,
    pub sizes: Vec<Bucket>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ReportKey {
    pub generation: u64,
    pub scope: NodeId,
    pub by_alloc: bool,
    pub top_n: usize,
}

/// Something the user asked for on a file or folder. Collected while the
/// views are drawn (the tree is locked for reading then) and carried out afterwards.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Open(NodeId),
    Reveal(NodeId),
    CopyPath(NodeId),
    Properties(NodeId),
    Delete {
        id: NodeId,
        permanent: bool,
    },
    Refresh(NodeId),
    Focus(NodeId),
    ShowInTree(NodeId),
    ShowInTreemap(NodeId),
    Scan(String),
    CloseRoot(NodeId),
    /// Ask about the marked entries of the list.
    DeleteMarked,
}

/// What a failed delete left behind.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Left {
    /// Everything, as far as can be told.
    All,
    /// Perhaps only a part of the folder.
    Part,
    /// Nothing: it was gone before.
    Nothing,
}

impl Left {
    pub(super) fn after(target: &Target, permanent: bool) -> Left {
        match target.check() {
            Err(Problem::Gone) => Left::Nothing,
            Ok(()) if permanent && target.is_dir && !target.is_link => Left::Part,
            _ => Left::All,
        }
    }
}

pub enum Msg {
    ScanDone {
        path: String,
        result: Result<(ScanInfo, bool), String>,
    },
    Refreshed {
        path: String,
        old: NodeId,
        /// `None`: the folder does not exist any more.
        result: Result<Option<NodeId>, String>,
    },
    Report(ReportKey, Arc<Report>),
    Search(u64, Arc<SearchResult>),
    Deleted {
        id: NodeId,
        path: String,
        permanent: bool,
        result: Result<(), (String, Left)>,
    },
    PickedFolder(Option<PathBuf>),
    Snapshots(Vec<(PathBuf, SnapshotMeta)>),
    SnapshotSaved(Result<PathBuf, String>),
    SnapshotOpened(Result<(PathBuf, SnapshotMeta), String>),
    Diff(u64, Result<Arc<Diff>, String>),
    Exported(Result<(PathBuf, u64), String>),
    /// The automatic snapshot of a finished scan was written.
    AutoSnapshot {
        path: String,
        result: Result<Option<Baseline>, String>,
    },
    Cleanup(CleanupKey, Arc<Suggestions>),
    /// A batch from the Cleanup page went to the Recycle Bin (or did not).
    BatchDeleted {
        done: Vec<(NodeId, String)>,
        failed: Vec<(NodeId, String, String, Left)>,
    },
    RecycleBin(Option<(u64, u64)>),
    /// A junk scan ended (its number, what it found).
    JunkFound(u64, Result<Arc<crate::junk::Report>, String>),
    /// A cleaning ended, with what went wrong as a whole.
    JunkCleaned(crate::junk::Outcome, Vec<String>),
    /// A folder was picked for the exclusion list.
    Exclude(String),
}

/// A pending "really delete?" question.
pub struct Confirm {
    pub id: NodeId,
    pub path: String,
    pub target: Target,
    /// Does the drive have a Recycle Bin at all?
    pub bin: bool,
    pub is_dir: bool,
    pub size: u64,
    pub files: u64,
    pub dirs: u64,
    pub permanent: bool,
}

pub struct Toast {
    pub text: String,
    pub error: bool,
    pub born: Instant,
}

struct Shot {
    path: PathBuf,
    frames: u32,
    requested: bool,
}

pub struct App {
    pub(super) demo: bool,
    pub(super) elevated: bool,
    pub(super) settings: Settings,
    pub(super) app_dir: PathBuf,
    pub(super) tab: Tab,
    pub(super) utc_offset: i64,
    pub(super) now: i64,

    pub(super) tree: Arc<RwLock<Tree>>,
    /// The tree generation the caches below were built for.
    pub(super) seen_generation: u64,
    pub(super) drives: Vec<Drive>,
    pub(super) scans: Vec<ScanInfo>,
    pub(super) jobs: Vec<ScanJob>,
    /// The folder all views look at ("focus"); `ROOT` = everything scanned.
    pub(super) scope: NodeId,
    pub(super) selected: Option<NodeId>,
    pub(super) actions: Vec<Action>,

    // Folder tree
    pub(super) expanded: HashSet<NodeId>,
    pub(super) tree_rows: Vec<(NodeId, u16)>,
    pub(super) tree_rows_dirty: bool,
    pub(super) tree_sort: (super::tree_view::TreeCol, bool),
    pub(super) scroll_to: Option<NodeId>,
    pub(super) tree_scroll: f32,
    pub(super) denied_cache: (u64, Vec<NodeId>),
    pub(super) pane_map: TreemapView,
    pub(super) full_map: TreemapView,
    pub(super) map_highlight: Option<crate::filetypes::Category>,
    pub(super) context_node: Option<NodeId>,

    // Lists
    pub(super) report: Option<(ReportKey, Arc<Report>)>,
    pub(super) report_pending: Option<ReportKey>,
    pub(super) largest_mode: usize,
    /// Entries picked in a list (Largest, Age, Search) to go together.
    pub(super) marked: HashSet<NodeId>,
    /// What is being deleted right now.
    pub(super) deleting: Vec<String>,
    pub(super) age_mode: usize,

    // Search
    pub(super) search: super::lists_view::SearchState,
    pub(super) focus_search: bool,

    // Compare
    pub(super) compare: super::compare_view::CompareState,

    // Cleanup
    pub(super) cleanup: CleanupState,
    pub(super) junk: JunkState,

    pub(super) confirm: Option<Confirm>,
    pub(super) about_open: bool,
    pub(super) toasts: Vec<Toast>,
    pub(super) menu_registered: bool,

    pub(super) tx: Sender<Msg>,
    rx: Receiver<Msg>,
    pub(super) logo: Option<TextureHandle>,
    shot: Option<Shot>,
}

/// Starts the window.
pub fn run(options: Options, icon: egui::IconData) -> eframe::Result<()> {
    sys::set_demo(options.demo);
    let viewport = egui::ViewportBuilder::default()
        .with_title(if options.demo {
            "SpaceForge (demo)"
        } else {
            "SpaceForge"
        })
        .with_inner_size([1280.0, 800.0])
        .with_min_inner_size([980.0, 620.0])
        .with_icon(icon.clone());
    let native = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        "SpaceForge",
        native,
        Box::new(move |cc| Ok(Box::new(App::new(cc, options, icon)))),
    )
}

/// Puts a finished scan into the shared tree. Returns true when existing
/// node ids were invalidated (the whole tree was swapped or compacted).
fn integrate(shared: &RwLock<Tree>, fresh: Tree, path: &str) -> bool {
    let mut t = shared.write().unwrap_or_else(|e| e.into_inner());
    let roots = t.roots();
    let existing = roots
        .iter()
        .copied()
        .find(|&r| t.name(r).eq_ignore_ascii_case(path));
    if roots.len() == existing.is_some() as usize {
        // Nothing else in the view: take the new tree as it is (no copy).
        let generation = t.generation();
        *t = fresh;
        t.ensure_generation_above(generation);
        return true;
    }
    if let Some(r) = existing {
        t.remove(r);
    }
    t.graft(ROOT, &fresh);
    drop(fresh);
    if t.dead_count() * 4 > t.len() {
        *t = t.compact();
        return true;
    }
    existing.is_some()
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, options: Options, icon: egui::IconData) -> Self {
        let ctx = &cc.egui_ctx;
        theme::install(ctx);
        let app_dir = if options.demo {
            // Nothing is read from or written to this folder in demo mode; an
            // invented path keeps the real user name out of screenshots.
            PathBuf::from("C:\\Users\\Alex\\AppData\\Local\\SpaceForge")
        } else {
            sys::app_dir()
        };
        let (mut settings, damaged) = if options.demo {
            (Settings::default(), None)
        } else {
            Settings::load_reporting(&app_dir)
        };
        if options.light {
            settings.theme = crate::settings::ThemeChoice::Light;
        }
        theme::apply_choice(ctx, settings.theme);

        let logo = (icon.width > 0).then(|| {
            let image = egui::ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            );
            ctx.load_texture("logo", image, egui::TextureOptions::LINEAR)
        });
        let (tx, rx) = channel();
        let now = now_unix();
        let mut app = App {
            demo: options.demo,
            elevated: if options.demo {
                true
            } else {
                sys::is_elevated()
            },
            settings,
            app_dir,
            tab: Tab::Drives,
            utc_offset: sys::utc_offset_secs(),
            now,
            tree: Arc::new(RwLock::new(Tree::new())),
            seen_generation: u64::MAX,
            drives: Vec::new(),
            scans: Vec::new(),
            jobs: Vec::new(),
            scope: ROOT,
            selected: None,
            actions: Vec::new(),
            expanded: HashSet::new(),
            tree_rows: Vec::new(),
            tree_rows_dirty: true,
            tree_sort: (super::tree_view::TreeCol::Size, false),
            scroll_to: None,
            tree_scroll: 0.0,
            denied_cache: (u64::MAX, Vec::new()),
            pane_map: TreemapView::default(),
            full_map: TreemapView::default(),
            map_highlight: None,
            context_node: None,
            report: None,
            report_pending: None,
            largest_mode: 0,
            marked: HashSet::new(),
            deleting: Vec::new(),
            age_mode: 0,
            search: Default::default(),
            focus_search: false,
            compare: Default::default(),
            cleanup: Default::default(),
            junk: Default::default(),
            confirm: None,
            about_open: false,
            toasts: Vec::new(),
            menu_registered: false,
            tx,
            rx,
            logo,
            shot: options.screenshot.clone().map(|path| Shot {
                path,
                frames: 0,
                requested: false,
            }),
        };
        if app.demo {
            app.load_demo();
        } else {
            app.drives = drives::list();
            app.menu_registered = crate::shellmenu::is_registered();
            app.reload_snapshots(ctx);
            for p in &options.paths {
                app.start_scan(ctx, p);
            }
            if !options.paths.is_empty() {
                app.tab = Tab::Tree;
            }
        }
        if let Some(text) = damaged {
            app.toast(text, true);
        }
        app.apply_view(options.view.as_deref().unwrap_or(""));
        app.apply_junk_view(ctx, options.view.as_deref().unwrap_or(""));
        app
    }

    fn load_demo(&mut self) {
        let t = demo::tree(self.now, false);
        let before = demo::tree(self.now, true);
        let before_c = before.roots().first().map(|&r| *before.node(r));
        self.drives = demo::drives();
        self.scans = t
            .roots()
            .iter()
            .enumerate()
            .map(|(i, &r)| {
                let n = t.node(r);
                ScanInfo {
                    path: t.name(r).to_string(),
                    method: Method::Mft,
                    elapsed_ms: [2840, 910][i.min(1)],
                    denied: if i == 0 { 1 } else { 0 },
                    note: String::new(),
                    files: n.files as u64,
                    dirs: n.dirs as u64,
                    size: n.size,
                    alloc: n.alloc,
                    volume: None,
                    since: before_c.filter(|_| i == 0).map(|old| Since {
                        snapshot: PathBuf::from(
                            "C:\\Users\\Alex\\AppData\\Local\\SpaceForge\\snapshots\\scan-last-month.sfsnap",
                        ),
                        created: self.now - 31 * 86_400 - 9000,
                        size: n.size as i64 - old.size as i64,
                        files: n.files as i64 - old.files as i64,
                    }),
                }
            })
            .collect();
        if let Some(&first) = t.roots().first() {
            self.expanded.insert(first);
        }
        *self.tree.write().unwrap_or_else(|e| e.into_inner()) = t;
        self.compare.load_demo(self.now);
    }

    /// Opens the tab / dialog named on the command line (used for screenshots).
    fn apply_view(&mut self, view: &str) {
        let tree = self.tree.clone();
        let tree = tree.read().unwrap_or_else(|e| e.into_inner());
        let find = |path: &str| -> Option<NodeId> {
            let mut found = None;
            tree.walk(ROOT, |id, n| {
                if found.is_none() && n.is_dir() && tree.path(id).eq_ignore_ascii_case(path) {
                    found = Some(id);
                }
            });
            found
        };
        match view {
            "tree" | "folders" => {
                self.tab = Tab::Tree;
                if let Some(users) = find("C:\\Users") {
                    self.expanded.insert(users);
                    if let Some(alex) = find("C:\\Users\\Alex") {
                        self.expanded.insert(alex);
                        self.selected = Some(alex);
                    }
                }
            }
            "treemap" => {
                self.tab = Tab::Treemap;
                self.scope = tree.roots().first().copied().unwrap_or(ROOT);
            }
            "types" => self.tab = Tab::Types,
            "largest" => self.tab = Tab::Largest,
            "largest-folders" => {
                self.tab = Tab::Largest;
                self.largest_mode = 1;
            }
            "largest-selected" => {
                self.tab = Tab::Largest;
                self.marked = crate::analysis::largest_files(&tree, ROOT, 5, false)
                    .into_iter()
                    .skip(1)
                    .take(3)
                    .collect();
            }
            "age" => self.tab = Tab::Age,
            "search" => {
                self.tab = Tab::Search;
                self.search.demo_fill();
            }
            "compare" => self.tab = Tab::Compare,
            "names" => {
                // Kurdish and Arabic names, in the tree and in the treemap below it.
                self.tab = Tab::Tree;
                if let Some(docs) = find("C:\\Users\\Alex\\Documents") {
                    self.scope = docs;
                    let folder = tree
                        .children(docs)
                        .find(|&c| bidi::needs_native(tree.name(c)));
                    if let Some(folder) = folder {
                        self.expanded.insert(folder);
                        self.selected = Some(folder);
                    }
                }
            }
            "cleanup" => {
                self.tab = Tab::Cleanup;
                self.cleanup.from_scan = true;
            }
            "cleanup-confirm" => {
                self.tab = Tab::Cleanup;
                self.cleanup.from_scan = true;
                self.cleanup.demo_pick = true;
            }
            "settings" => self.tab = Tab::Settings,
            "about" => self.about_open = true,
            "delete" => {
                self.tab = Tab::Tree;
                if let Some(id) = find("C:\\Users\\Alex\\AppData\\Local\\Temp") {
                    for p in ["C:\\Users", "C:\\Users\\Alex", "C:\\Users\\Alex\\AppData"] {
                        if let Some(x) = find(p) {
                            self.expanded.insert(x);
                        }
                    }
                    if let Some(x) = find("C:\\Users\\Alex\\AppData\\Local") {
                        self.expanded.insert(x);
                    }
                    self.selected = Some(id);
                    let n = tree.node(id);
                    self.confirm = Some(Confirm {
                        id,
                        path: tree.path(id),
                        target: Target::of(&tree, id, None),
                        bin: true,
                        is_dir: true,
                        size: n.size,
                        files: n.files as u64,
                        dirs: n.dirs as u64,
                        permanent: false,
                    });
                }
            }
            _ => {}
        }
    }

    /// The steps of the junk cleaner, for screenshots. Outside the demo only
    /// the page itself opens: a scan is the user's to start.
    fn apply_junk_view(&mut self, ctx: &egui::Context, view: &str) {
        let Some(step) = view.strip_prefix("junk") else {
            return;
        };
        self.tab = Tab::Cleanup;
        self.elevated &= !self.demo; // the usual case
        if !self.demo || step.is_empty() {
            return;
        }
        self.start_junk_scan(ctx);
        match step {
            "-admin" => self.junk.show_end = true,
            "-settings" => {
                self.tab = Tab::Settings;
                self.junk.show_end = true;
                self.settings.clean_remind_days = 30;
                self.settings.clean_exclude = vec!["C:\\Tools\\build-cache".into(), "*.log".into()];
            }
            "-files" => self.show_junk_files("user-temp"),
            "-confirm" => self.junk.confirm = true,
            "-done" => self.start_cleaning(ctx),
            _ => {}
        }
    }

    // ----------------------------------------------------------------------------------
    // Background work
    // ----------------------------------------------------------------------------------

    pub(super) fn toast(&mut self, text: impl Into<String>, error: bool) {
        self.toasts.push(Toast {
            text: text.into(),
            error,
            born: Instant::now(),
        });
    }

    fn scan_options(&self) -> ScanOptions {
        ScanOptions {
            use_mft: self.settings.use_mft,
            threads: self.settings.threads,
            owners: self.settings.owners,
        }
    }

    /// Scans a drive or folder in the background and adds it to the view
    /// (replacing an earlier scan of the same path).
    pub(super) fn start_scan(&mut self, ctx: &egui::Context, path: &str) {
        let path = normalize_root(path);
        if path.is_empty() {
            return;
        }
        if self.demo {
            self.toast("Demo mode shows an invented scan; nothing is read.", false);
            return;
        }
        if self.jobs.iter().any(|j| j.path.eq_ignore_ascii_case(&path)) {
            return;
        }
        self.settings.remember(&path);
        let _ = self.settings.save(&self.app_dir);
        let progress = Arc::new(Progress::default());
        self.jobs.push(ScanJob {
            path: path.clone(),
            progress: progress.clone(),
            started: Instant::now(),
            refresh_of: None,
        });
        let (tx, c, shared, opts) = (
            self.tx.clone(),
            ctx.clone(),
            self.tree.clone(),
            self.scan_options(),
        );
        std::thread::spawn(move || {
            let volume = sys::volume_serial(&path);
            let result = scan::scan(&path, &opts, &progress).map(|out| {
                let root = out.tree.roots().first().copied().unwrap_or(ROOT);
                let n = *out.tree.node(root);
                let info = ScanInfo {
                    path: out.tree.name(root).to_string(),
                    method: out.method,
                    elapsed_ms: out.elapsed_ms,
                    denied: out.denied,
                    note: out.note,
                    files: n.files as u64,
                    dirs: n.dirs as u64,
                    size: n.size,
                    alloc: n.alloc,
                    volume,
                    since: None,
                };
                let reset = integrate(&shared, out.tree, &info.path);
                (info, reset)
            });
            let _ = tx.send(Msg::ScanDone { path, result });
            c.request_repaint();
        });
    }

    /// Reads one folder again and swaps it into the tree.
    fn start_refresh(&mut self, ctx: &egui::Context, id: NodeId) {
        let (id, path, is_root, target) = {
            let t = self.tree.read().unwrap_or_else(|e| e.into_inner());
            if !t.is_live(id) || id == ROOT {
                return;
            }
            // A file or a link is refreshed with the folder it is in.
            let n = t.node(id);
            let id = if n.is_dir() && !n.has(flags::REPARSE) {
                id
            } else {
                n.parent
            };
            let is_root = t.node(id).has(flags::ROOT);
            (id, t.path(id), is_root, self.target(&t, id))
        };
        if is_root {
            self.start_scan(ctx, &path);
            return;
        }
        if self.demo {
            self.toast("Demo mode shows an invented scan; nothing is read.", false);
            return;
        }
        if self.jobs.iter().any(|j| j.path.eq_ignore_ascii_case(&path)) {
            return;
        }
        let progress = Arc::new(Progress::default());
        self.jobs.push(ScanJob {
            path: path.clone(),
            progress: progress.clone(),
            started: Instant::now(),
            refresh_of: Some(id),
        });
        let (tx, c, shared) = (self.tx.clone(), ctx.clone(), self.tree.clone());
        let opts = ScanOptions {
            use_mft: false,
            ..self.scan_options()
        };
        std::thread::spawn(move || {
            let read_again = || {
                let fresh = match target.check() {
                    Ok(()) => Some(scan::scan(&path, &opts, &progress)?.tree),
                    Err(Problem::Gone) => None,
                    Err(Problem::Changed(why)) => return Err(why),
                };
                let mut t = shared.write().unwrap_or_else(|e| e.into_inner());
                if !t.is_live(id) || !t.path(id).eq_ignore_ascii_case(&path) {
                    return Err("The folder is no longer part of the scan.".to_string());
                }
                match fresh {
                    Some(fresh) => t
                        .replace(id, &fresh)
                        .map(Some)
                        .ok_or_else(|| "The folder could not be read again.".to_string()),
                    None => {
                        t.remove(id);
                        Ok(None)
                    }
                }
            };
            let result = read_again();
            let _ = tx.send(Msg::Refreshed {
                path,
                old: id,
                result,
            });
            c.request_repaint();
        });
    }

    pub(super) fn cancel_scan(&mut self, path: &str) {
        for j in &self.jobs {
            if j.path.eq_ignore_ascii_case(path) {
                j.progress.cancel.store(true, Ordering::SeqCst);
            }
        }
    }

    pub(super) fn pick_folder(&mut self, ctx: &egui::Context) {
        if self.demo {
            self.toast("Demo mode shows an invented scan; nothing is read.", false);
            return;
        }
        let (tx, c) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let picked = rfd::FileDialog::new()
                .set_title("Choose a folder to analyze")
                .pick_folder();
            let _ = tx.send(Msg::PickedFolder(picked));
            c.request_repaint();
        });
    }

    pub(super) fn report_key(&self, generation: u64) -> ReportKey {
        ReportKey {
            generation,
            scope: self.scope,
            by_alloc: self.settings.by_alloc,
            top_n: self.settings.top_n,
        }
    }

    /// The report for the current scope, if it is ready; otherwise starts
    /// computing it and returns the previous one (stale) meanwhile.
    pub(super) fn ensure_report(
        &mut self,
        ctx: &egui::Context,
        generation: u64,
    ) -> Option<(Arc<Report>, bool)> {
        let key = self.report_key(generation);
        let fresh = self
            .report
            .as_ref()
            .map(|(k, _)| *k == key)
            .unwrap_or(false);
        if !fresh && self.report_pending != Some(key) {
            self.report_pending = Some(key);
            let (tx, c, shared, now) = (self.tx.clone(), ctx.clone(), self.tree.clone(), self.now);
            std::thread::spawn(move || {
                let t = shared.read().unwrap_or_else(|e| e.into_inner());
                if !t.is_live(key.scope) {
                    return;
                }
                let (s, a, n) = (key.scope, key.by_alloc, key.top_n);
                let report = Report {
                    exts: analysis::by_extension(&t, s, a),
                    cats: analysis::by_category(&t, s, a),
                    owners: analysis::by_owner(&t, s, a),
                    largest_files: analysis::largest_files(&t, s, n, a),
                    largest_dirs: analysis::largest_dirs(&t, s, n, a),
                    oldest: analysis::oldest_files(&t, s, n),
                    newest: analysis::newest_files(&t, s, n),
                    age: analysis::age_buckets(&t, s, now),
                    sizes: analysis::size_buckets(&t, s),
                };
                drop(t);
                let _ = tx.send(Msg::Report(key, Arc::new(report)));
                c.request_repaint();
            });
        }
        self.report.as_ref().map(|(_, r)| (r.clone(), fresh))
    }

    /// What a delete of `id` is held against right before it happens.
    pub(super) fn target(&self, tree: &Tree, id: NodeId) -> Target {
        let root = tree.path(tree.root_of(id));
        let scan = self
            .scans
            .iter()
            .find(|s| s.path.eq_ignore_ascii_case(&root));
        Target::of(tree, id, scan.and_then(|s| s.volume))
    }

    /// Takes an item that is not on the disk any more out of the view.
    fn forget_node(&mut self, id: NodeId, path: &str) -> Option<u64> {
        let mut t = self.tree.write().unwrap_or_else(|e| e.into_inner());
        let known = t.is_live(id) && t.path(id) == path;
        let freed = known.then(|| t.node(id).alloc);
        if known {
            t.remove(id);
        }
        drop(t);
        self.cleanup.checked.remove(&id);
        self.marked.remove(&id);
        if self.selected == Some(id) {
            self.selected = None;
        }
        self.tree_rows_dirty = true;
        freed
    }

    /// Shows what a failed delete left on the disk.
    fn after_failed_delete(&mut self, ctx: &egui::Context, id: NodeId, path: &str, left: Left) {
        match left {
            Left::All => {}
            Left::Nothing => {
                self.forget_node(id, path);
            }
            Left::Part => {
                let same = {
                    let t = self.tree.read().unwrap_or_else(|e| e.into_inner());
                    t.is_live(id) && t.path(id) == path
                };
                if same {
                    self.start_refresh(ctx, id);
                }
            }
        }
    }

    fn reset_view_state(&mut self) {
        self.marked.clear();
        self.scope = ROOT;
        self.selected = None;
        self.expanded.clear();
        self.context_node = None;
        self.confirm = None;
        self.tree_rows_dirty = true;
        self.report = None;
        self.search.result = None;
        self.cleanup.forget();
        let t = self.tree.read().unwrap_or_else(|e| e.into_inner());
        let roots = t.roots();
        if roots.len() == 1 {
            self.expanded.insert(roots[0]);
        }
    }

    fn drain_messages(&mut self, ctx: &egui::Context) {
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                Msg::ScanDone { path, result } => {
                    self.jobs.retain(|j| {
                        !(j.refresh_of.is_none() && j.path.eq_ignore_ascii_case(&path))
                    });
                    match result {
                        Ok((info, reset)) => {
                            self.scans
                                .retain(|s| !s.path.eq_ignore_ascii_case(&info.path));
                            let speed = ((info.files + info.dirs) * 1000)
                                .checked_div(info.elapsed_ms)
                                .unwrap_or(0);
                            self.toast(
                                format!(
                                    "{}: {} in {} files, scanned in {} ({} items per second).",
                                    info.path,
                                    fmt_size(info.size),
                                    fmt_count(info.files),
                                    crate::util::fmt_duration_ms(info.elapsed_ms),
                                    fmt_count(speed)
                                ),
                                false,
                            );
                            let scanned = info.path.clone();
                            self.scans.push(info);
                            if reset {
                                self.reset_view_state();
                            }
                            self.record_history(ctx, &scanned);
                            self.tree_rows_dirty = true;
                            self.drives = drives::list();
                            if self.tab == Tab::Drives && self.jobs.is_empty() {
                                self.tab = Tab::Tree;
                            }
                        }
                        Err(e) if e == scan::CANCELLED => {
                            self.toast(format!("Scan of {path} was stopped."), false)
                        }
                        Err(e) => self.toast(e, true),
                    }
                }
                Msg::Refreshed { path, old, result } => {
                    self.jobs.retain(|j| j.refresh_of != Some(old));
                    match result {
                        Ok(None) => {
                            self.expanded.remove(&old);
                            if self.selected == Some(old) {
                                self.selected = None;
                            }
                            if self.scope == old {
                                self.set_scope(ROOT);
                            }
                            self.tree_rows_dirty = true;
                            self.toast(
                                format!("{path} does not exist any more and was taken out."),
                                false,
                            );
                        }
                        Ok(Some(new)) => {
                            if self.expanded.remove(&old) {
                                self.expanded.insert(new);
                            }
                            if self.selected == Some(old) {
                                self.selected = Some(new);
                            }
                            if self.scope == old {
                                self.scope = new;
                            }
                            self.tree_rows_dirty = true;
                            self.toast(format!("Refreshed {path}."), false);
                        }
                        Err(e) if e == scan::CANCELLED => {}
                        Err(e) => self.toast(e, true),
                    }
                }
                Msg::Report(key, report) => {
                    if self.report_pending == Some(key) {
                        self.report_pending = None;
                    }
                    self.report = Some((key, report));
                }
                Msg::Search(seq, result) => self.search.receive(seq, result),
                Msg::Deleted {
                    id,
                    path,
                    permanent,
                    result,
                } => {
                    if let Some(i) = self.deleting.iter().position(|p| *p == path) {
                        self.deleting.remove(i);
                    }
                    self.drives = drives::list();
                    if let Err((e, left)) = result {
                        self.toast(e, true);
                        self.after_failed_delete(ctx, id, &path, left);
                    } else {
                        let size = self.forget_node(id, &path).unwrap_or(0);
                        self.toast(
                            format!(
                                "{} {path} ({} freed{}).",
                                if permanent { "Deleted" } else { "Recycled" },
                                fmt_size(size),
                                if permanent {
                                    ""
                                } else {
                                    " once the Recycle Bin is emptied"
                                }
                            ),
                            false,
                        );
                    }
                }
                Msg::PickedFolder(Some(p)) => {
                    self.start_scan(ctx, &p.to_string_lossy());
                }
                Msg::PickedFolder(None) => {}
                Msg::Snapshots(list) => self.compare.set_snapshots(list),
                Msg::AutoSnapshot { path, result } => match result {
                    Ok(base) => {
                        let offset = self.utc_offset;
                        let mut said = None;
                        // Scans with and without administrator rights see
                        // different folders: that is no growth.
                        let elevated = self.elevated;
                        if let (Some(base), Some(info)) = (
                            base.filter(|b| !history::other_rights(&b.meta.label, elevated)),
                            self.scans
                                .iter_mut()
                                .find(|s| s.path.eq_ignore_ascii_case(&path)),
                        ) {
                            let since = Since {
                                snapshot: base.path,
                                created: base.meta.created,
                                size: info.size as i64 - base.meta.size as i64,
                                files: info.files as i64 - base.meta.files as i64,
                            };
                            said = Some(format!("{path} {}.", since.sentence(offset)));
                            info.since = Some(since);
                        }
                        if let Some(text) = said {
                            self.toast(text, false);
                        }
                        self.reload_snapshots(ctx);
                    }
                    Err(e) => self.toast(
                        format!("This scan could not be kept for a later comparison: {e}"),
                        true,
                    ),
                },
                Msg::Cleanup(key, result) => self.cleanup.receive(key, result),
                Msg::RecycleBin(usage) => self.cleanup.bin = usage,
                Msg::JunkFound(run, result) => self.junk_found(run, result),
                Msg::JunkCleaned(outcome, problems) => self.junk_cleaned(outcome, problems),
                Msg::Exclude(path) => {
                    if !self.settings.clean_exclude.contains(&path) {
                        self.settings.clean_exclude.push(path);
                        self.save_junk_settings();
                        self.forget_junk();
                    }
                }
                Msg::BatchDeleted { done, failed } => {
                    let count = done.len() as u64;
                    let mut freed = 0u64;
                    for (id, path) in &done {
                        freed += self.forget_node(*id, path).unwrap_or(0);
                    }
                    self.cleanup.busy = false;
                    self.cleanup.bin_asked = None;
                    self.drives = drives::list();
                    if count > 0 {
                        self.toast(
                            format!(
                                "Moved {} {} to the Recycle Bin ({} freed once it is emptied).",
                                fmt_count(count),
                                if count == 1 { "item" } else { "items" },
                                fmt_size(freed)
                            ),
                            false,
                        );
                    }
                    if let Some((_, path, error, _)) = failed.first() {
                        let more = match failed.len() - 1 {
                            0 => String::new(),
                            n => format!(" {n} more could not be moved either."),
                        };
                        self.toast(format!("{path} could not be moved: {error}{more}"), true);
                    }
                    for (id, path, _, left) in failed {
                        self.after_failed_delete(ctx, id, &path, left);
                    }
                }
                Msg::SnapshotSaved(result) => match result {
                    Ok(p) => {
                        self.toast(
                            format!(
                                "Snapshot saved: {}",
                                p.file_name().unwrap_or_default().to_string_lossy()
                            ),
                            false,
                        );
                        self.reload_snapshots(ctx);
                    }
                    Err(e) => self.toast(e, true),
                },
                Msg::SnapshotOpened(result) => match result {
                    Ok(entry) => {
                        self.compare.snapshots.retain(|(p, _)| *p != entry.0);
                        self.compare.snapshots.insert(0, entry);
                        self.compare.old = Some(0);
                        self.compare.new = None;
                    }
                    Err(e) => self.toast(e, true),
                },
                Msg::Diff(seq, result) => self.compare.receive(seq, result),
                Msg::Exported(result) => match result {
                    Ok((p, rows)) => self.toast(
                        format!(
                            "Exported {} entries to {}",
                            fmt_count(rows),
                            p.file_name().unwrap_or_default().to_string_lossy()
                        ),
                        false,
                    ),
                    Err(e) => self.toast(e, true),
                },
            }
        }
        if !self.jobs.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }
    }

    /// Carries out what the views asked for while the tree was locked.
    fn apply_actions(&mut self, ctx: &egui::Context) {
        if self.actions.is_empty() {
            return;
        }
        let actions = std::mem::take(&mut self.actions);
        for action in actions {
            let info = |id: NodeId| -> Option<(String, crate::tree::Node)> {
                let t = self.tree.read().unwrap_or_else(|e| e.into_inner());
                t.is_live(id).then(|| (t.path(id), *t.node(id)))
            };
            match action {
                Action::Open(id) => {
                    if let Some((path, _)) = info(id) {
                        if let Err(e) = sys::open_path(&path) {
                            self.toast(e, !self.demo);
                        }
                    }
                }
                Action::Reveal(id) => {
                    if let Some((path, _)) = info(id) {
                        if let Err(e) = sys::reveal_in_explorer(&path) {
                            self.toast(e, !self.demo);
                        }
                    }
                }
                Action::Properties(id) => {
                    if let Some((path, _)) = info(id) {
                        if let Err(e) = sys::show_properties(&path) {
                            self.toast(e, !self.demo);
                        }
                    }
                }
                Action::CopyPath(id) => {
                    if let Some((path, _)) = info(id) {
                        ctx.copy_text(path);
                        self.toast("Path copied.", false);
                    }
                }
                Action::Delete { id, permanent } => {
                    if let Some((path, n)) = info(id) {
                        if n.has(flags::ROOT) || sys::is_protected_path(&path) {
                            self.toast(
                                format!("{path} is protected and cannot be deleted here."),
                                true,
                            );
                        } else {
                            let target = {
                                let t = self.tree.read().unwrap_or_else(|e| e.into_inner());
                                self.target(&t, id)
                            };
                            self.confirm = Some(Confirm {
                                id,
                                target,
                                bin: self.demo || sys::has_recycle_bin(&path),
                                path,
                                is_dir: n.is_dir(),
                                size: n.size,
                                files: n.files as u64,
                                dirs: n.dirs as u64,
                                permanent,
                            });
                        }
                    }
                }
                Action::DeleteMarked => {
                    if !self.cleanup.busy {
                        let shared = self.tree.clone();
                        let t = shared.read().unwrap_or_else(|e| e.into_inner());
                        let picked = self.marked.iter().copied().collect();
                        self.ask_batch(&t, picked);
                    }
                }
                Action::Refresh(id) => self.start_refresh(ctx, id),
                Action::Focus(id) => self.set_scope(id),
                Action::ShowInTree(id) => self.show_in_tree(id),
                Action::ShowInTreemap(id) => {
                    let target = {
                        let t = self.tree.read().unwrap_or_else(|e| e.into_inner());
                        if t.is_live(id) {
                            if t.node(id).is_dir() {
                                id
                            } else {
                                t.node(id).parent
                            }
                        } else {
                            ROOT
                        }
                    };
                    self.set_scope(target);
                    self.selected = Some(id);
                    self.tab = Tab::Treemap;
                }
                Action::Scan(path) => self.start_scan(ctx, &path),
                Action::CloseRoot(id) => {
                    let mut t = self.tree.write().unwrap_or_else(|e| e.into_inner());
                    if t.is_live(id) && t.node(id).has(flags::ROOT) {
                        let path = t.name(id).to_string();
                        t.remove(id);
                        if t.dead_count() * 4 > t.len() || t.is_empty() {
                            *t = t.compact();
                        }
                        drop(t);
                        self.scans.retain(|s| !s.path.eq_ignore_ascii_case(&path));
                        self.reset_view_state();
                    }
                }
            }
        }
    }

    pub(super) fn set_scope(&mut self, id: NodeId) {
        if self.scope != id {
            self.scope = id;
            self.tree_rows_dirty = true;
            self.search.dirty = true;
        }
    }

    /// Switches to the folder tree with `id` visible and selected.
    pub(super) fn show_in_tree(&mut self, id: NodeId) {
        let t = self.tree.read().unwrap_or_else(|e| e.into_inner());
        if !t.is_live(id) {
            return;
        }
        if !t.is_within(id, self.scope) {
            self.scope = ROOT;
        }
        let mut cur = t.node(id).parent;
        while cur != crate::tree::NONE && cur != ROOT {
            self.expanded.insert(cur);
            cur = t.node(cur).parent;
        }
        drop(t);
        self.selected = Some(id);
        self.scroll_to = Some(id);
        self.tree_rows_dirty = true;
        self.tab = Tab::Tree;
    }

    fn run_delete(&mut self, ctx: &egui::Context, c: Confirm) {
        if self.demo {
            // Nothing real exists: just take it out of the invented scan.
            let mut t = self.tree.write().unwrap_or_else(|e| e.into_inner());
            if t.is_live(c.id) {
                t.remove(c.id);
            }
            drop(t);
            if self.selected == Some(c.id) {
                self.selected = None;
            }
            self.tree_rows_dirty = true;
            self.toast(
                format!(
                    "Demo: {} removed from the view ({}). Nothing on this PC was touched.",
                    c.path,
                    fmt_size(c.size)
                ),
                false,
            );
            return;
        }
        self.deleting.push(c.path.clone());
        let (tx, cx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let result = c
                .target
                .remove(c.permanent)
                .map_err(|e| (e, Left::after(&c.target, c.permanent)));
            let _ = tx.send(Msg::Deleted {
                id: c.id,
                path: c.path,
                permanent: c.permanent,
                result,
            });
            cx.request_repaint();
        });
    }

    /// Keeps the finished scan of `path` as an automatic snapshot and learns
    /// from the one before it how much the place grew.
    fn record_history(&mut self, ctx: &egui::Context, path: &str) {
        if self.demo || !self.settings.auto_snapshots {
            return;
        }
        let (tx, c, shared, dir, path) = (
            self.tx.clone(),
            ctx.clone(),
            self.tree.clone(),
            self.snapshot_dir(),
            path.to_string(),
        );
        let (now, elevated) = (now_unix(), self.elevated);
        std::thread::spawn(move || {
            let t = shared.read().unwrap_or_else(|e| e.into_inner());
            let Some(root) = t
                .roots()
                .into_iter()
                .find(|&r| t.name(r).eq_ignore_ascii_case(&path))
            else {
                return;
            };
            let result = history::record(&t, root, &dir, now, elevated);
            drop(t);
            let _ = tx.send(Msg::AutoSnapshot { path, result });
            c.request_repaint();
        });
    }

    /// Folders dropped on the window are scanned; snapshot files are opened.
    fn handle_drops(&mut self, ctx: &egui::Context) {
        let files: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        if files.is_empty() {
            return;
        }
        if self.demo {
            self.toast("Demo mode shows an invented scan; nothing is read.", false);
            return;
        }
        let (mut scans, mut other) = (0, 0);
        for path in files {
            match Dropped::classify(&path, path.is_dir()) {
                Dropped::Scan(p) => {
                    self.start_scan(ctx, &p);
                    scans += 1;
                }
                Dropped::Snapshot(p) => {
                    let result = crate::snapshot::read_meta(&p).map(|m| (p, m));
                    let _ = self.tx.send(Msg::SnapshotOpened(result));
                    self.tab = Tab::Compare;
                }
                Dropped::Other => other += 1,
            }
        }
        if scans > 0 && self.tab == Tab::Compare {
            self.tab = Tab::Drives;
        }
        if other > 0 && scans == 0 {
            self.toast(
                "Drop a folder or a drive to scan it, or a snapshot file to compare with.",
                false,
            );
        }
    }

    /// While something is dragged over the window: say what dropping does.
    fn drop_hint(&mut self, ctx: &egui::Context) {
        if self.shot.is_some() || ctx.input(|i| i.raw.hovered_files.is_empty()) {
            return;
        }
        let p = pal_ctx(ctx);
        let screen = ctx.screen_rect();
        let painter = ctx.layer_painter(egui::LayerId::new(
            egui::Order::Foreground,
            egui::Id::new("drop-hint"),
        ));
        painter.rect_filled(screen, 0, p.bg.gamma_multiply(0.86));
        painter.rect_stroke(
            screen.shrink(18.0),
            CornerRadius::same(16),
            Stroke::new(2.0_f32, p.accent),
            egui::StrokeKind::Inside,
        );
        painter.text(
            screen.center(),
            Align2::CENTER_CENTER,
            "Drop a folder or a drive to scan it",
            semibold(22.0),
            p.text,
        );
    }

    // ----------------------------------------------------------------------------------
    // Menus shared by all views
    // ----------------------------------------------------------------------------------

    /// The context menu of a file or folder.
    pub(super) fn node_menu(&mut self, ui: &mut Ui, tree: &Tree, id: NodeId) {
        if !tree.is_live(id) || id == ROOT {
            ui.label("Nothing here");
            return;
        }
        let p = pal(ui);
        let n = tree.node(id);
        let is_dir = n.is_dir();
        ui.set_min_width(230.0);
        widgets::path_label(ui, tree.name(id), 13.0, true, p.muted);
        ui.separator();
        let mut push = |a: Action, ui: &mut Ui| {
            self.actions.push(a);
            ui.close_menu();
        };
        if ui.button(Icon::OPEN.with("Open")).clicked() {
            push(Action::Open(id), ui);
        }
        if ui
            .button(Icon::FOLDER_OPEN.with("Show in Explorer"))
            .clicked()
        {
            push(Action::Reveal(id), ui);
        }
        if ui.button(Icon::COPY.with("Copy path")).clicked() {
            push(Action::CopyPath(id), ui);
        }
        if ui.button(Icon::INFO.with("Properties")).clicked() {
            push(Action::Properties(id), ui);
        }
        ui.separator();
        if ui.button(Icon::TREE.with("Show in folder tree")).clicked() {
            push(Action::ShowInTree(id), ui);
        }
        if ui.button(Icon::TREEMAP.with("Show in treemap")).clicked() {
            push(Action::ShowInTreemap(id), ui);
        }
        if is_dir && !n.has(flags::REPARSE) {
            if ui
                .button(Icon::ZOOM_IN.with("Focus on this folder"))
                .clicked()
            {
                push(Action::Focus(id), ui);
            }
            if ui
                .button(Icon::REFRESH.with("Refresh this folder"))
                .clicked()
            {
                push(Action::Refresh(id), ui);
            }
        }
        if n.has(flags::ROOT) {
            if ui
                .button(Icon::CLOSE.with("Remove from the view"))
                .clicked()
            {
                push(Action::CloseRoot(id), ui);
            }
        } else {
            ui.separator();
            let marked = self.marked.len();
            if marked > 1 && self.marked.contains(&id) && self.tab.has_list() {
                let label = format!("Move {marked} selected items to Recycle Bin");
                if ui.button(Icon::DELETE.with(&label)).clicked() {
                    push(Action::DeleteMarked, ui);
                }
                return;
            }
            if ui
                .button(Icon::DELETE.with("Move to Recycle Bin"))
                .clicked()
            {
                push(
                    Action::Delete {
                        id,
                        permanent: false,
                    },
                    ui,
                );
            }
            if ui
                .button(RichText::new(Icon::DELETE.with("Delete permanently…")).color(p.danger))
                .clicked()
            {
                push(
                    Action::Delete {
                        id,
                        permanent: true,
                    },
                    ui,
                );
            }
        }
    }

    /// "All scans > C:\ > Users > Alex" with the size basis switch on the right.
    pub(super) fn scope_bar(&mut self, ui: &mut Ui, tree: &Tree) {
        let p = pal(ui);
        let mut chain = Vec::new();
        let mut cur = self.scope;
        while cur != ROOT && cur != crate::tree::NONE && tree.is_live(cur) {
            chain.push(cur);
            cur = tree.node(cur).parent;
        }
        chain.reverse();
        let mut go: Option<NodeId> = None;
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 32.0),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                let crumb = |ui: &mut Ui, text: String, active: bool| -> bool {
                    if bidi::needs_native(&text) {
                        // Drawn by Windows: joined letters, right-to-left order.
                        if let Some(size) = bidi::measure(ui, &text, 13.5, active) {
                            let (rect, resp) =
                                ui.allocate_exact_size(vec2(size.x + 16.0, 26.0), Sense::click());
                            if active {
                                ui.painter()
                                    .rect_filled(rect, CornerRadius::same(7), p.selected);
                            } else if resp.hovered() {
                                ui.painter()
                                    .rect_filled(rect, CornerRadius::same(7), p.hover);
                            }
                            bidi::paint(
                                ui,
                                rect.shrink2(vec2(8.0, 0.0)),
                                &text,
                                13.5,
                                active,
                                if active { p.text } else { p.muted },
                                false,
                            );
                            return resp.clicked();
                        }
                    }
                    let rt = if active {
                        RichText::new(text).font(semibold(13.5)).color(p.text)
                    } else {
                        RichText::new(text).size(13.5).color(p.muted)
                    };
                    ui.add(
                        egui::Button::new(rt)
                            .fill(if active {
                                p.selected
                            } else {
                                Color32::TRANSPARENT
                            })
                            .stroke(Stroke::NONE)
                            .corner_radius(CornerRadius::same(7))
                            .min_size(vec2(0.0, 26.0)),
                    )
                    .clicked()
                };
                if crumb(ui, Icon::HOME.with("All scans"), chain.is_empty()) {
                    go = Some(ROOT);
                }
                // Keep the bar on one line: show the last few levels only.
                let skip = chain.len().saturating_sub(5);
                if skip > 0 {
                    ui.label(RichText::new("…").color(p.faint));
                }
                for (i, &id) in chain.iter().enumerate().skip(skip) {
                    ui.label(
                        RichText::new(Icon::CHEVRON_RIGHT.glyph())
                            .size(10.0)
                            .color(p.faint),
                    );
                    let name = tree.name(id);
                    let shown: String = if name.chars().count() > 28 {
                        format!("{}…", name.chars().take(27).collect::<String>())
                    } else {
                        name.to_string()
                    };
                    if crumb(ui, shown, i + 1 == chain.len()) {
                        go = Some(id);
                    }
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if let Some(i) = widgets::segmented(
                        ui,
                        &["Size", "Size on disk"],
                        self.settings.by_alloc as usize,
                    ) {
                        self.settings.by_alloc = i == 1;
                        let _ = self.settings.save(&self.app_dir);
                        self.tree_rows_dirty = true;
                        self.search.dirty = true;
                    }
                    if self.scope != ROOT {
                        let up = tree.node(self.scope).parent;
                        if widgets::icon_button(ui, Icon::UP, "Up one level (Backspace)").clicked()
                        {
                            go = Some(up);
                        }
                    }
                });
            },
        );
        if let Some(id) = go {
            self.set_scope(id);
        }
    }

    // ----------------------------------------------------------------------------------
    // Keyboard and screenshots
    // ----------------------------------------------------------------------------------

    fn handle_keys(&mut self, ctx: &egui::Context) {
        let typing = ctx.wants_keyboard_input();
        let (find, refresh, escape, delete, shift, back, copy, tabs) = ctx.input(|i| {
            let mut tab = None;
            for (k, n) in [
                (Key::Num1, 0),
                (Key::Num2, 1),
                (Key::Num3, 2),
                (Key::Num4, 3),
                (Key::Num5, 4),
                (Key::Num6, 5),
                (Key::Num7, 6),
                (Key::Num8, 7),
                (Key::Num9, 8),
            ] {
                if i.modifiers.command && i.key_pressed(k) {
                    tab = Some(n);
                }
            }
            (
                i.modifiers.command && i.key_pressed(Key::F),
                i.key_pressed(Key::F5),
                i.key_pressed(Key::Escape),
                i.key_pressed(Key::Delete),
                i.modifiers.shift,
                i.key_pressed(Key::Backspace),
                i.modifiers.command && i.key_pressed(Key::C),
                tab,
            )
        });
        if let Some(n) = tabs {
            self.tab = [
                Tab::Drives,
                Tab::Tree,
                Tab::Treemap,
                Tab::Types,
                Tab::Largest,
                Tab::Age,
                Tab::Search,
                Tab::Compare,
                Tab::Cleanup,
            ][n];
        }
        if find {
            self.tab = Tab::Search;
            self.focus_search = true;
        }
        if refresh {
            match self.selected {
                Some(id) if self.tab != Tab::Drives => self.actions.push(Action::Refresh(id)),
                _ => {
                    let paths: Vec<String> = self.scans.iter().map(|s| s.path.clone()).collect();
                    for p in paths {
                        self.actions.push(Action::Scan(p));
                    }
                }
            }
        }
        if escape {
            if self.confirm.is_some() {
                self.confirm = None;
            } else if self.cleanup.confirm.is_some() {
                self.cleanup.confirm = None;
            } else if self.junk.confirm {
                self.junk.confirm = false;
            } else if self.junk.files.is_some() {
                self.junk.files = None;
            } else if self.about_open {
                self.about_open = false;
            } else if self.map_highlight.is_some() {
                self.map_highlight = None;
            } else if !self.marked.is_empty() {
                self.marked.clear();
            } else {
                self.selected = None;
            }
        }
        let junk_page = self.tab == Tab::Cleanup && !self.cleanup.from_scan;
        if typing
            || junk_page
            || self.confirm.is_some()
            || self.cleanup.confirm.is_some()
            || self.about_open
        {
            return;
        }
        let marked = self.tab.has_list() && !self.marked.is_empty();
        if delete && marked {
            self.actions.push(Action::DeleteMarked);
        }
        if let Some(id) = self.selected {
            if delete && !marked {
                self.actions.push(Action::Delete {
                    id,
                    permanent: shift || !self.settings.recycle,
                });
            }
            if copy {
                self.actions.push(Action::CopyPath(id));
            }
        }
        if back && self.scope != ROOT && !matches!(self.tab, Tab::Drives | Tab::Settings) {
            let up = {
                let t = self.tree.read().unwrap_or_else(|e| e.into_inner());
                if t.is_live(self.scope) {
                    t.node(self.scope).parent
                } else {
                    ROOT
                }
            };
            self.set_scope(up);
        }
    }

    fn handle_screenshot(&mut self, ctx: &egui::Context) {
        let Some(shot) = &mut self.shot else { return };
        ctx.request_repaint();
        shot.frames += 1;
        if shot.frames == 1 {
            ctx.set_pixels_per_point(1.0);
        }
        if shot.frames == 3 {
            // Now that one point is one pixel, this gives an exact 1280 x 800 image.
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(vec2(1280.0, 800.0)));
        }
        let image = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Screenshot { image, .. } => Some(image.clone()),
                _ => None,
            })
        });
        if let Some(image) = image {
            let [w, h] = image.size;
            if let Some(parent) = shot.path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let result = image::save_buffer(
                &shot.path,
                image.as_raw(),
                w as u32,
                h as u32,
                image::ColorType::Rgba8,
            );
            if let Err(e) = result {
                eprintln!("screenshot failed: {e}");
            }
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            self.shot = None;
            return;
        }
        let busy = self.report_pending.is_some()
            || self.cleanup.pending.is_some()
            || (self.tab == Tab::Cleanup
                && self.cleanup.from_scan
                && self.cleanup.result.is_none())
            || self.junk.busy()
            || !self.jobs.is_empty()
            || self.search.pending()
            || self.compare.pending();
        if !shot.requested && shot.frames > 40 && (!busy || shot.frames > 1500) {
            shot.requested = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
    }

    // ----------------------------------------------------------------------------------
    // Frame: header and navigation
    // ----------------------------------------------------------------------------------

    fn header(&mut self, ctx: &egui::Context) {
        let p = pal_ctx(ctx);
        egui::TopBottomPanel::top("header")
            .exact_height(64.0)
            .frame(
                Frame::new()
                    .fill(p.rail)
                    .inner_margin(Margin::symmetric(18, 0)),
            )
            .show(ctx, |ui| {
                let full = ui.max_rect();
                ui.painter().hline(
                    full.x_range().expand(18.0),
                    full.bottom(),
                    Stroke::new(1.0_f32, p.border),
                );
                ui.horizontal_centered(|ui| {
                    // Brand
                    let (rect, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                    if let Some(logo) = &self.logo {
                        ui.painter().image(
                            logo.id(),
                            rect,
                            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }
                    ui.add_space(2.0);
                    ui.label(RichText::new("SpaceForge").font(semibold(19.0)));
                    if self.demo {
                        widgets::badge(ui, "DEMO", p.info)
                            .on_hover_text("Invented data. Nothing on this PC is read or changed.");
                    }
                    ui.add_space(190.0 - ui.min_rect().width().min(190.0));

                    // Search
                    let search_width = (ui.available_width() - 400.0).clamp(220.0, 460.0);
                    Frame::new()
                        .fill(if p.dark { p.card } else { p.bg })
                        .stroke(Stroke::new(1.0_f32, p.border))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            ui.set_width(search_width);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(Icon::SEARCH.glyph())
                                        .size(14.0)
                                        .color(p.faint),
                                );
                                let edit = egui::TextEdit::singleline(&mut self.search.text)
                                    .hint_text(
                                        RichText::new("Search files and folders, e.g. *.iso")
                                            .color(p.faint),
                                    )
                                    .frame(false)
                                    .desired_width(ui.available_width() - 56.0)
                                    .font(regular(15.0));
                                let resp = ui.add(edit);
                                if resp.changed() {
                                    self.search.dirty = true;
                                    self.tab = Tab::Search;
                                }
                                if self.focus_search {
                                    resp.request_focus();
                                    self.focus_search = false;
                                }
                                if !self.search.text.is_empty() {
                                    if widgets::icon_button(ui, Icon::CLOSE, "Clear search")
                                        .clicked()
                                    {
                                        self.search.text.clear();
                                        self.search.dirty = true;
                                    }
                                } else {
                                    ui.label(RichText::new("Ctrl+F").size(11.5).color(p.faint));
                                }
                            });
                        });

                    // Right side: elevation and About
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if widgets::icon_button(ui, Icon::INFO, "About SpaceForge").clicked() {
                            self.about_open = true;
                        }
                        if widgets::icon_button(ui, Icon::REFRESH, "Scan everything again (F5)")
                            .clicked()
                        {
                            let paths: Vec<String> =
                                self.scans.iter().map(|s| s.path.clone()).collect();
                            for path in paths {
                                self.actions.push(Action::Scan(path));
                            }
                        }
                        ui.add_space(6.0);
                        if self.elevated {
                            widgets::badge(ui, &Icon::SHIELD.with("Administrator"), p.accent)
                                .on_hover_text(
                                    "SpaceForge runs with administrator rights: NTFS drives are \
                                     read through the master file table, which takes seconds.",
                                );
                        } else {
                            if widgets::ghost_button(ui, "Restart as administrator")
                                .on_hover_text(
                                    "Restart as administrator for the fast scan: whole NTFS \
                                     drives in seconds instead of minutes.",
                                )
                                .clicked()
                            {
                                self.restart_elevated(ctx);
                            }
                            widgets::badge(ui, &Icon::WARNING.with("Standard rights"), p.warn)
                                .on_hover_text(
                                    "Without administrator rights drives are scanned folder by \
                                     folder, and protected folders are skipped.",
                                );
                        }
                    });
                });
            });
    }

    pub(super) fn restart_elevated(&mut self, ctx: &egui::Context) {
        let args: Vec<String> = self
            .scans
            .iter()
            .map(|s| {
                // A trailing backslash before the quote would escape it.
                let p = s.path.trim_end_matches('\\');
                if p.len() == 2 {
                    format!("\"{p}\\\\\"")
                } else {
                    format!("\"{p}\"")
                }
            })
            .collect();
        match sys::restart_as_admin(&args.join(" ")) {
            Ok(()) => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Err(e) => self.toast(e, !self.demo),
        }
    }

    fn rail(&mut self, ctx: &egui::Context) {
        let p = pal_ctx(ctx);
        let has_scan = !self.scans.is_empty();
        egui::SidePanel::left("rail")
            .exact_width(208.0)
            .resizable(false)
            .frame(
                Frame::new()
                    .fill(p.rail)
                    .inner_margin(Margin::symmetric(10, 14)),
            )
            .show(ctx, |ui| {
                let full = ui.max_rect();
                ui.painter().vline(
                    full.right() + 10.0,
                    full.y_range().expand(14.0),
                    Stroke::new(1.0_f32, p.border),
                );
                ui.spacing_mut().item_spacing.y = 4.0;
                let snapshots = self.compare.snapshots.len();
                let items: [(Tab, Icon, &str, Option<usize>); 10] = [
                    (Tab::Drives, Icon::DRIVE, "Drives", Some(self.drives.len())),
                    (Tab::Tree, Icon::TREE, "Folders", None),
                    (Tab::Treemap, Icon::TREEMAP, "Treemap", None),
                    (Tab::Types, Icon::PIE, "File types", None),
                    (Tab::Largest, Icon::RANK, "Largest", None),
                    (Tab::Age, Icon::CLOCK, "Age and size", None),
                    (Tab::Search, Icon::FILTER, "Search", None),
                    (Tab::Compare, Icon::COMPARE, "Compare", Some(snapshots)),
                    (Tab::Cleanup, Icon::BROOM, "Cleanup", None),
                    (Tab::Settings, Icon::SETTINGS, "Settings", None),
                ];
                for (tab, icon, label, count) in items {
                    if tab == Tab::Settings {
                        ui.add_space(8.0);
                        widgets::divider(ui);
                        ui.add_space(8.0);
                    }
                    let active = self.tab == tab;
                    let (rect, resp) =
                        ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
                    if active {
                        ui.painter()
                            .rect_filled(rect, CornerRadius::same(9), p.selected);
                        let bar = Rect::from_min_size(
                            rect.left_center() - vec2(0.0, 9.0),
                            vec2(3.0, 18.0),
                        );
                        ui.painter()
                            .rect_filled(bar, CornerRadius::same(2), p.accent);
                    } else if resp.hovered() {
                        ui.painter()
                            .rect_filled(rect, CornerRadius::same(9), p.hover);
                    }
                    let needs_scan = !matches!(
                        tab,
                        Tab::Drives | Tab::Compare | Tab::Cleanup | Tab::Settings
                    );
                    let fg = if active {
                        p.text
                    } else if needs_scan && !has_scan {
                        p.faint
                    } else {
                        p.muted
                    };
                    ui.painter().text(
                        rect.left_center() + vec2(24.0, 0.0),
                        Align2::CENTER_CENTER,
                        icon.glyph(),
                        regular(16.0),
                        if active { p.accent } else { fg },
                    );
                    ui.painter().text(
                        rect.left_center() + vec2(46.0, -1.0),
                        Align2::LEFT_CENTER,
                        label,
                        if active {
                            semibold(14.5)
                        } else {
                            regular(14.5)
                        },
                        fg,
                    );
                    if let Some(n) = count.filter(|n| *n > 0) {
                        ui.painter().text(
                            rect.right_center() - vec2(12.0, 1.0),
                            Align2::RIGHT_CENTER,
                            n.to_string(),
                            regular(12.5),
                            p.faint,
                        );
                    }
                    if resp.clicked() {
                        self.tab = tab;
                    }
                }
                ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
                    ui.add_space(2.0);
                    ui.horizontal(|ui| {
                        ui.add_space(12.0);
                        ui.label(
                            RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION")))
                                .size(12.0)
                                .color(p.faint),
                        );
                    });
                    if let Some(path) = self.deleting.first() {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.add_space(4.0);
                            ui.add(egui::Spinner::new().size(13.0).color(p.accent));
                            ui.label(RichText::new("Deleting").size(12.5).color(p.muted));
                            let name = path.rsplit('\\').next().unwrap_or(path);
                            widgets::path_label(ui, name, 12.5, true, p.text);
                        });
                    }
                    // Running scans stay visible from every tab.
                    for job in self.jobs.iter().rev().take(3) {
                        ui.add_space(6.0);
                        Frame::new()
                            .fill(p.card)
                            .stroke(Stroke::new(1.0_f32, p.border))
                            .corner_radius(CornerRadius::same(9))
                            .inner_margin(Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.horizontal(|ui| {
                                    ui.add(egui::Spinner::new().size(13.0).color(p.accent));
                                    widgets::path_label(ui, &job.path, 12.5, true, p.text);
                                });
                                let files = job.progress.files.load(Ordering::Relaxed);
                                let bytes = job.progress.bytes.load(Ordering::Relaxed);
                                ui.label(
                                    RichText::new(format!(
                                        "{} files · {} · {} s",
                                        fmt_count(files),
                                        fmt_size(bytes),
                                        job.started.elapsed().as_secs()
                                    ))
                                    .size(11.5)
                                    .color(p.muted),
                                );
                            });
                    }
                });
            });
    }

    // ----------------------------------------------------------------------------------
    // Dialogs and toasts
    // ----------------------------------------------------------------------------------

    fn confirm_dialog(&mut self, ctx: &egui::Context) {
        let Some(confirm) = &self.confirm else { return };
        let p = pal_ctx(ctx);
        let mut decision: Option<bool> = None;
        let mut flip = false;
        let modal = egui::Modal::new(egui::Id::new("confirm-delete"))
            .frame(
                Frame::new()
                    .fill(p.card)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(Margin::same(22)),
            )
            .show(ctx, |ui| {
                ui.set_width(520.0);
                let what = if confirm.is_dir { "folder" } else { "file" };
                ui.label(
                    RichText::new(if confirm.permanent {
                        format!("Delete this {what} permanently?")
                    } else {
                        format!("Move this {what} to the Recycle Bin?")
                    })
                    .font(semibold(19.0)),
                );
                ui.add_space(2.0);
                ui.label(
                    RichText::new(if confirm.permanent {
                        "It is removed from the disk right away and cannot be brought back."
                    } else if !confirm.bin {
                        "This drive has no Recycle Bin. The item can only be deleted \
                         permanently; tick the box below if that is what you want."
                    } else {
                        "It stays in the Recycle Bin until you empty it, so the space is \
                         freed only then. If it is too large for the bin, Windows asks \
                         before deleting it for good."
                    })
                    .color(if confirm.permanent || confirm.bin {
                        p.muted
                    } else {
                        p.warn
                    }),
                );
                ui.add_space(6.0);
                Frame::new()
                    .fill(p.bg)
                    .corner_radius(CornerRadius::same(10))
                    .inner_margin(Margin::same(12))
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        widgets::path_label_wrapped(ui, &confirm.path, 14.0, true, p.text);
                        let mut line = fmt_size(confirm.size);
                        if confirm.is_dir {
                            line.push_str(&format!(
                                " · {} files · {} folders",
                                fmt_count(confirm.files),
                                fmt_count(confirm.dirs)
                            ));
                        }
                        ui.label(RichText::new(line).color(p.muted));
                    });
                ui.add_space(6.0);
                let mut permanent = confirm.permanent;
                if widgets::checkbox(
                    ui,
                    &mut permanent,
                    "Delete permanently (skip the Recycle Bin)",
                )
                .changed()
                {
                    flip = true;
                }
                ui.add_space(8.0);
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), 36.0),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        let label = if confirm.permanent {
                            "Delete permanently"
                        } else {
                            "Move to Recycle Bin"
                        };
                        let possible = confirm.permanent || confirm.bin;
                        if widgets::danger_button(ui, label, possible).clicked() {
                            decision = Some(true);
                        }
                        if widgets::ghost_button(ui, "Cancel").clicked() {
                            decision = Some(false);
                        }
                    },
                );
            });
        if flip {
            if let Some(c) = &mut self.confirm {
                c.permanent = !c.permanent;
            }
        }
        if modal.should_close() && decision.is_none() {
            decision = Some(false);
        }
        match decision {
            Some(true) => {
                if let Some(c) = self.confirm.take() {
                    self.run_delete(ctx, c);
                }
            }
            Some(false) => self.confirm = None,
            None => {}
        }
    }

    fn about_dialog(&mut self, ctx: &egui::Context) {
        if !self.about_open {
            return;
        }
        let p = pal_ctx(ctx);
        let mut close = false;
        let modal = egui::Modal::new(egui::Id::new("about"))
            .frame(
                Frame::new()
                    .fill(p.card)
                    .stroke(Stroke::new(1.0_f32, p.border))
                    .corner_radius(CornerRadius::same(16))
                    .inner_margin(Margin::same(28)),
            )
            .show(ctx, |ui| {
                ui.set_width(380.0);
                ui.vertical_centered(|ui| {
                    let (rect, _) = ui.allocate_exact_size(vec2(84.0, 84.0), Sense::hover());
                    if let Some(logo) = &self.logo {
                        ui.painter().image(
                            logo.id(),
                            rect,
                            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }
                    ui.add_space(6.0);
                    ui.label(RichText::new("SpaceForge").font(semibold(26.0)));
                    ui.label(
                        RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION")))
                            .color(p.muted),
                    );
                    ui.add_space(10.0);
                    ui.label("See what fills your drives, and take the space back.");
                    ui.add_space(10.0);
                    ui.label(RichText::new("Developed by Zheer Khalid").font(semibold(15.0)));
                    ui.add_space(2.0);
                    if ui
                        .link(RichText::new("zheer.dev").color(p.accent))
                        .clicked()
                    {
                        let _ = sys::open_url("https://zheer.dev");
                    }
                    if ui
                        .link(RichText::new("github.com/zheerkhalid/spaceforge").color(p.accent))
                        .clicked()
                    {
                        let _ = sys::open_url("https://github.com/zheerkhalid/spaceforge");
                    }
                    ui.add_space(10.0);
                    ui.label(
                        RichText::new("Free and open source under the MIT License.")
                            .size(12.0)
                            .color(p.faint),
                    );
                    ui.add_space(14.0);
                    if widgets::primary_button(ui, "Close", true).clicked() {
                        close = true;
                    }
                });
            });
        if close || modal.should_close() {
            self.about_open = false;
        }
    }

    fn toasts_ui(&mut self, ctx: &egui::Context) {
        self.toasts
            .retain(|t| t.born.elapsed().as_secs_f32() < if t.error { 8.0 } else { 4.5 });
        if self.toasts.is_empty() || self.shot.is_some() {
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(250));
        let p = pal_ctx(ctx);
        egui::Area::new(egui::Id::new("toasts"))
            .anchor(Align2::RIGHT_BOTTOM, vec2(-18.0, -18.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.with_layout(Layout::bottom_up(Align::Max), |ui| {
                    for t in self.toasts.iter().rev().take(4) {
                        let color = if t.error { p.danger } else { p.accent };
                        Frame::new()
                            .fill(p.card)
                            .stroke(Stroke::new(1.0_f32, color.gamma_multiply(0.7)))
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(14, 10))
                            .show(ui, |ui| {
                                ui.set_max_width(440.0);
                                ui.horizontal(|ui| {
                                    let icon = if t.error { Icon::ERROR } else { Icon::DONE };
                                    ui.label(RichText::new(icon.glyph()).color(color));
                                    if bidi::needs_native(&t.text) {
                                        widgets::path_label(ui, &t.text, 14.0, false, p.text)
                                            .on_hover_text(t.text.as_str());
                                    } else {
                                        ui.add(egui::Label::new(t.text.as_str()).wrap());
                                    }
                                });
                            });
                    }
                });
            });
    }

    /// The standard page header: title, subtitle and right-aligned actions.
    pub(super) fn page_header(
        ui: &mut Ui,
        title: &str,
        subtitle: &str,
        actions: impl FnOnce(&mut Ui),
    ) {
        let p = pal(ui);
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new(title).font(semibold(24.0)));
                ui.label(RichText::new(subtitle).color(p.muted));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), actions);
        });
        ui.add_space(6.0);
    }

    /// Shown by the analysis tabs while there is nothing to analyze.
    pub(super) fn nothing_scanned(&mut self, ui: &mut Ui) {
        let p = pal(ui);
        if let Some(job) = self.jobs.first() {
            let files = job.progress.files.load(Ordering::Relaxed);
            let bytes = job.progress.bytes.load(Ordering::Relaxed);
            widgets::busy_state(
                ui,
                &format!("Scanning {}", job.path),
                &format!("{} files · {}", fmt_count(files), fmt_size(bytes)),
            );
            return;
        }
        widgets::empty_state(
            ui,
            Icon::DRIVE,
            p.accent,
            "Nothing scanned yet",
            "Pick a drive or a folder on the Drives page to see where the space went.",
        );
        ui.vertical_centered(|ui| {
            if widgets::primary_button(ui, "Go to Drives", true).clicked() {
                self.tab = Tab::Drives;
            }
        });
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_messages(ctx);
        self.handle_keys(ctx);
        self.handle_drops(ctx);
        self.handle_screenshot(ctx);

        self.header(ctx);
        self.rail(ctx);

        let p = pal_ctx(ctx);
        let shared = self.tree.clone();
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(p.bg)
                    .inner_margin(Margin::symmetric(24, 18)),
            )
            .show(ctx, |ui| {
                // A worker may hold the write lock for a moment (adding a scan).
                let Ok(tree) = shared.try_read() else {
                    widgets::busy_state(ui, "Updating", "");
                    ctx.request_repaint_after(std::time::Duration::from_millis(50));
                    return;
                };
                let tree: &Tree = &tree;
                if tree.generation() != self.seen_generation {
                    self.seen_generation = tree.generation();
                    self.tree_rows_dirty = true;
                    self.search.dirty = true;
                }
                if !tree.is_live(self.scope) {
                    self.scope = ROOT;
                }
                if let Some(s) = self.selected {
                    if !tree.is_live(s) {
                        self.selected = None;
                    }
                }
                let needs_scan = !matches!(
                    self.tab,
                    Tab::Drives | Tab::Compare | Tab::Cleanup | Tab::Settings
                );
                if needs_scan && tree.is_empty() {
                    self.nothing_scanned(ui);
                    return;
                }
                match self.tab {
                    Tab::Drives => self.drives_ui(ui, tree),
                    Tab::Tree => self.tree_ui(ui, tree),
                    Tab::Treemap => self.treemap_ui(ui, tree),
                    Tab::Types => self.types_ui(ui, tree),
                    Tab::Largest => self.largest_ui(ui, tree),
                    Tab::Age => self.age_ui(ui, tree),
                    Tab::Search => self.search_ui(ui, tree),
                    Tab::Compare => self.compare_ui(ui, tree),
                    Tab::Cleanup => self.cleanup_page(ui, tree),
                    Tab::Settings => self.settings_ui(ui),
                }
            });

        self.apply_actions(ctx);
        self.confirm_dialog(ctx);
        self.batch_dialog(ctx);
        self.junk_dialogs(ctx);
        self.about_dialog(ctx);
        self.drop_hint(ctx);
        self.toasts_ui(ctx);
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        // Screenshots must not depend on where the mouse happens to be:
        // no hover highlights, no tooltips.
        if self.shot.is_some() {
            raw_input.events.retain(|e| {
                !matches!(
                    e,
                    egui::Event::PointerMoved(_)
                        | egui::Event::MouseMoved(_)
                        | egui::Event::PointerButton { .. }
                        | egui::Event::MouseWheel { .. }
                )
            });
            raw_input.events.push(egui::Event::PointerGone);
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.junk.progress.cancel.store(true, Ordering::SeqCst);
        for j in &self.jobs {
            j.progress.cancel.store(true, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_change_since_last_time_reads_naturally() {
        let mut since = Since {
            snapshot: PathBuf::from("x.sfsnap"),
            created: 1_800_000_000,
            size: 3 << 30,
            files: 12,
        };
        assert_eq!(since.sentence(0), "grew by 3.0 GB since 2027-01-15");
        since.size = -(512 << 20);
        assert_eq!(since.sentence(0), "shrank by 512 MB since 2027-01-15");
        since.size = 0;
        assert_eq!(since.sentence(0), "same size as on 2027-01-15");
    }

    #[test]
    fn dropped_things_are_told_apart() {
        let folder = Path::new("D:\\Projects");
        assert_eq!(
            Dropped::classify(folder, true),
            Dropped::Scan("D:\\Projects".into())
        );
        let snap = Path::new("D:\\Backups\\March.SFSNAP");
        assert_eq!(
            Dropped::classify(snap, false),
            Dropped::Snapshot(snap.to_path_buf())
        );
        assert_eq!(
            Dropped::classify(Path::new("D:\\holiday.jpg"), false),
            Dropped::Other
        );
        // A folder is scanned whatever it is called.
        assert_eq!(
            Dropped::classify(Path::new("D:\\odd.sfsnap"), true),
            Dropped::Scan("D:\\odd.sfsnap".into())
        );
    }
}
