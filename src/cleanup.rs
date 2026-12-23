//! Cleanup suggestions: things in a scan that are usually safe to remove.
//!
//! This module only *lists*. It never deletes anything: the window shows the
//! list, nothing is ticked to begin with, and what the user ticks goes to the
//! Recycle Bin after a confirmation.
//!
//! The rules are deliberately narrow. A folder is only called temporary or a
//! cache when it sits in one of the places Windows and programs use for that,
//! never because of its name alone somewhere in the user's documents.

use crate::export::csv_text;
use crate::tree::{flags, NodeId, Tree, ROOT};
use crate::util::fmt_date;
use std::io::{self, Write};

const DAY: i64 = 86_400;

/// Why something is suggested.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// What is inside the temporary folders.
    Temp,
    /// Cache folders of programs (below `AppData`).
    Cache,
    /// Crash dumps, and big log files nobody wrote to for a while.
    Dumps,
    /// Things in a Downloads folder that have not changed for months.
    Downloads,
    /// Big files that have not changed for a long time.
    LargeOld,
}

impl Kind {
    pub const ALL: [Kind; 5] = [
        Kind::Temp,
        Kind::Cache,
        Kind::Dumps,
        Kind::Downloads,
        Kind::LargeOld,
    ];

    pub fn index(self) -> usize {
        self as usize
    }

    pub fn label(self) -> &'static str {
        match self {
            Kind::Temp => "Temporary files",
            Kind::Cache => "Caches",
            Kind::Dumps => "Crash dumps and logs",
            Kind::Downloads => "Old downloads",
            Kind::LargeOld => "Large and old files",
        }
    }

    /// One sentence for the user: what these are and what removing them means.
    pub fn hint(self) -> &'static str {
        match self {
            Kind::Temp => {
                "Left behind in the temporary folders. Programs that are running may still use \
                 the newest ones; Windows keeps those in place."
            }
            Kind::Cache => {
                "Copies that programs keep to start faster. They are built again when needed; \
                 close the program first."
            }
            Kind::Dumps => {
                "Memory dumps written after a crash, and large log files that have not been \
                 written to for a month."
            }
            Kind::Downloads => {
                "In a Downloads folder and unchanged for three months or more. Check before \
                 you remove them: installers are safe to drop, documents may not be."
            }
            Kind::LargeOld => {
                "At least 100 MB and unchanged for a year or more. These are your own files: \
                 look at each one before you remove it."
            }
        }
    }
}

/// The thresholds. [`Rules::new`] gives the ones the window uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    /// Unix seconds; ages are measured from here.
    pub now: i64,
    /// A download counts as old after this many days without a change.
    pub download_days: i64,
    /// Smallest "large" file, in bytes.
    pub large_min: u64,
    /// A large file counts as old after this many days without a change.
    pub large_days: i64,
    /// Smallest log file worth listing, in bytes.
    pub log_min: u64,
    /// A log file is listed after this many days without a change.
    pub log_days: i64,
    /// Entries kept per group (the largest ones). Totals count everything.
    pub max_items: usize,
    /// Rank by size on disk instead of size.
    pub by_alloc: bool,
}

impl Rules {
    pub fn new(now: i64) -> Rules {
        Rules {
            now,
            download_days: 90,
            large_min: 100 << 20,
            large_days: 365,
            log_min: 10 << 20,
            log_days: 30,
            max_items: 500,
            by_alloc: false,
        }
    }

    fn older_than(&self, mtime: i64, days: i64) -> bool {
        mtime > 0 && self.now - mtime >= days * DAY
    }
}

/// One suggested file or folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    pub id: NodeId,
    pub kind: Kind,
    pub is_dir: bool,
    pub size: u64,
    pub alloc: u64,
    /// Files inside (1 for a file).
    pub files: u64,
    pub mtime: i64,
}

/// Everything suggested for one reason.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub kind: Kind,
    /// The largest entries, largest first (at most [`Rules::max_items`]).
    pub items: Vec<Item>,
    /// How many entries were found, listed or not.
    pub count: u64,
    pub size: u64,
    pub alloc: u64,
    pub files: u64,
}

/// The suggestions for one scan: one group per [`Kind`], in that order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestions {
    pub groups: Vec<Group>,
}

impl Suggestions {
    pub fn group(&self, kind: Kind) -> &Group {
        &self.groups[kind.index()]
    }

    /// Bytes all suggestions take together.
    pub fn total(&self, by_alloc: bool) -> u64 {
        self.groups
            .iter()
            .map(|g| if by_alloc { g.alloc } else { g.size })
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.groups.iter().all(|g| g.count == 0)
    }

    /// All listed entries, group after group.
    pub fn items(&self) -> impl Iterator<Item = &Item> {
        self.groups.iter().flat_map(|g| g.items.iter())
    }
}

/// What the entries directly inside a folder are.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum Role {
    #[default]
    Normal,
    Temp,
    Dumps,
    Downloads,
}

/// Where in the drive a folder is, as far as the rules care.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Place {
    /// Folders below the drive root (0 = the root itself); `None` when the
    /// scan root is not on a drive letter.
    depth: Option<u16>,
    /// Below a folder named `AppData`.
    in_appdata: bool,
    /// Below Windows, the program folders or another system folder.
    in_system: bool,
    appdata: bool,
    appdata_local: bool,
    users: bool,
    profile: bool,
    windows: bool,
    role: Role,
}

/// Folders at the top of a drive whose contents are not the user's own files.
const SYSTEM_TOP: [&str; 10] = [
    "Windows",
    "Program Files",
    "Program Files (x86)",
    "ProgramData",
    "$Recycle.Bin",
    "System Volume Information",
    "Recovery",
    "$WinREAgent",
    "Windows.old",
    "MSOCache",
];

/// Folder names programs use for data they can build again.
const CACHE_NAMES: [&str; 9] = [
    "Cache",
    "Caches",
    "Code Cache",
    "GPUCache",
    "cache2",
    "INetCache",
    "D3DSCache",
    "ShaderCache",
    "CachedData",
];

const DUMP_EXTS: [&str; 3] = ["dmp", "mdmp", "hdmp"];
const LOG_EXTS: [&str; 2] = ["log", "etl"];

fn any_of(name: &str, list: &[&str]) -> bool {
    list.iter().any(|s| name.eq_ignore_ascii_case(s))
}

impl Place {
    fn drive_root() -> Place {
        Place {
            depth: Some(0),
            ..Default::default()
        }
    }

    /// The place of the folder `name` inside this one.
    fn enter(self, name: &str) -> Place {
        let eq = |s: &str| name.eq_ignore_ascii_case(s);
        let top = self.depth == Some(0);
        let appdata = eq("AppData");
        let role = if (self.appdata_local && eq("Temp"))
            || (self.windows && eq("Temp"))
            || (top && (eq("Temp") || eq("Tmp")))
        {
            Role::Temp
        } else if (self.appdata_local && eq("CrashDumps"))
            || (self.windows && (eq("Minidump") || eq("LiveKernelReports")))
        {
            Role::Dumps
        } else if self.profile && eq("Downloads") {
            Role::Downloads
        } else {
            Role::Normal
        };
        Place {
            depth: self.depth.map(|d| d.saturating_add(1)),
            in_appdata: self.in_appdata || appdata,
            in_system: self.in_system || (top && any_of(name, &SYSTEM_TOP)),
            appdata,
            appdata_local: self.appdata && eq("Local"),
            users: top && eq("Users"),
            profile: self.users,
            windows: top && eq("Windows"),
            role,
        }
    }

    /// The place of a scan root given by its full path (`C:\`, `C:\Users\Alex`).
    fn of_path(path: &str) -> Place {
        let b = path.as_bytes();
        let (mut place, rest) = if b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() {
            (Place::drive_root(), &path[2..])
        } else {
            (Place::default(), path)
        };
        for part in rest.split('\\').filter(|s| !s.is_empty()) {
            place = place.enter(part);
        }
        place
    }
}

/// Finds what could be cleaned up below `root` (`ROOT` = every scan).
///
/// Junctions and symbolic links are never listed and never followed, cloud
/// placeholders are left out (removing them frees nothing), and one entry is
/// never listed for two reasons.
pub fn suggest(tree: &Tree, root: NodeId, rules: &Rules) -> Suggestions {
    let mut groups: Vec<Group> = Kind::ALL
        .iter()
        .map(|&kind| Group {
            kind,
            items: Vec::new(),
            count: 0,
            size: 0,
            alloc: 0,
            files: 0,
        })
        .collect();
    let mut add = |kind: Kind, id: NodeId| {
        let n = tree.node(id);
        // Deleting a placeholder deletes the file in the cloud, too.
        let mut in_cloud = false;
        tree.walk(id, |_, n| in_cloud |= n.has(flags::OFFLINE));
        if in_cloud {
            return;
        }
        if n.size == 0 && n.alloc == 0 {
            return; // nothing to gain
        }
        let files = if n.is_dir() { n.files as u64 } else { 1 };
        let g = &mut groups[kind.index()];
        g.count += 1;
        g.size += n.size;
        g.alloc += n.alloc;
        g.files += files;
        g.items.push(Item {
            id,
            kind,
            is_dir: n.is_dir(),
            size: n.size,
            alloc: n.alloc,
            files,
            mtime: n.mtime,
        });
    };

    let mut stack: Vec<(NodeId, Place)> = Vec::new();
    if tree.is_live(root) {
        if root == ROOT {
            for r in tree.roots() {
                stack.push((r, Place::of_path(&tree.path(r))));
            }
        } else if tree.node(root).is_dir() {
            stack.push((root, Place::of_path(&tree.path(root))));
        }
    }
    while let Some((dir, place)) = stack.pop() {
        for child in tree.children(dir) {
            let n = tree.node(child);
            if n.has(flags::REPARSE) {
                continue;
            }
            match place.role {
                Role::Temp => {
                    add(Kind::Temp, child);
                    continue;
                }
                Role::Dumps => {
                    add(Kind::Dumps, child);
                    continue;
                }
                Role::Downloads if rules.older_than(n.mtime, rules.download_days) => {
                    add(Kind::Downloads, child);
                    continue;
                }
                _ => {}
            }
            if n.is_dir() {
                let name = tree.name(child);
                if place.in_appdata && any_of(name, &CACHE_NAMES) {
                    add(Kind::Cache, child);
                } else {
                    stack.push((child, place.enter(name)));
                }
            } else if !n.has(flags::HARDLINK) {
                let ext = tree.ext_name(n.ext);
                if any_of(ext, &DUMP_EXTS)
                    || (any_of(ext, &LOG_EXTS)
                        && n.size >= rules.log_min
                        && rules.older_than(n.mtime, rules.log_days))
                {
                    add(Kind::Dumps, child);
                } else if !place.in_system
                    && !n.has(flags::SYSTEM)
                    && !n.has(flags::OFFLINE)
                    && n.size >= rules.large_min
                    && rules.older_than(n.mtime, rules.large_days)
                {
                    add(Kind::LargeOld, child);
                }
            }
        }
    }
    for g in &mut groups {
        let key = |i: &Item| if rules.by_alloc { i.alloc } else { i.size };
        g.items
            .sort_unstable_by(|a, b| key(b).cmp(&key(a)).then(a.id.cmp(&b.id)));
        g.items.truncate(rules.max_items);
        g.items.shrink_to_fit();
    }
    Suggestions { groups }
}

/// Column titles of the suggestions list.
pub const CSV_HEADER: &str = "Reason,Path,Type,Size (bytes),Size on disk (bytes),Files,Modified";

/// Writes the listed suggestions as a CSV table. Returns the number of rows.
pub fn write_csv(
    tree: &Tree,
    suggestions: &Suggestions,
    utc_offset: i64,
    out: &mut dyn Write,
) -> io::Result<u64> {
    // A byte order mark, so that spreadsheets read the names as UTF-8.
    out.write_all("\u{feff}".as_bytes())?;
    writeln!(out, "{CSV_HEADER}\r")?;
    let mut rows = 0;
    let mut line = String::new();
    for item in suggestions.items() {
        if !tree.is_live(item.id) {
            continue;
        }
        line.clear();
        csv_text(&mut line, item.kind.label());
        line.push(',');
        csv_text(&mut line, &tree.path(item.id));
        line.push(',');
        line.push_str(if item.is_dir { "Folder" } else { "File" });
        line.push_str(&format!(
            ",{},{},{},{}",
            item.size,
            item.alloc,
            item.files,
            fmt_date(item.mtime, utc_offset)
        ));
        writeln!(out, "{line}\r")?;
        rows += 1;
    }
    Ok(rows)
}

/// Writes the suggestions list to a file.
pub fn export_csv(
    tree: &Tree,
    suggestions: &Suggestions,
    utc_offset: i64,
    path: &std::path::Path,
) -> Result<u64, String> {
    crate::sys::guard_write()?;
    let fail = |e: io::Error| format!("Could not write \"{}\": {e}", path.display());
    crate::util::write_file(path, |file| {
        let mut out = io::BufWriter::new(file);
        let rows = write_csv(tree, suggestions, utc_offset, &mut out)?;
        out.flush()?;
        Ok(rows)
    })
    .map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;
    const MB: u64 = 1 << 20;

    fn dir(t: &mut Tree, parent: NodeId, name: &str) -> NodeId {
        t.add(parent, name, flags::DIR, 0, 0, NOW - 400 * DAY)
    }

    fn file(t: &mut Tree, parent: NodeId, name: &str, size: u64, age_days: i64) -> NodeId {
        t.add(parent, name, 0, size, size, NOW - age_days * DAY)
    }

    fn ids(s: &Suggestions, kind: Kind) -> Vec<NodeId> {
        s.group(kind).items.iter().map(|i| i.id).collect()
    }

    /// `C:\Users\Alex\AppData\Local` in a fresh tree.
    fn profile(t: &mut Tree) -> (NodeId, NodeId, NodeId) {
        let c = t.add_root("C:\\", 0);
        let users = dir(t, c, "Users");
        let alex = dir(t, users, "Alex");
        let appdata = dir(t, alex, "AppData");
        let local = dir(t, appdata, "Local");
        (c, alex, local)
    }

    #[test]
    fn temp_folders_list_their_contents_not_themselves() {
        let mut t = Tree::new();
        let (c, alex, local) = profile(&mut t);
        let temp = dir(&mut t, local, "Temp");
        let a = file(&mut t, temp, "setup.tmp", 5 * MB, 2);
        let sub = dir(&mut t, temp, "install-1234");
        file(&mut t, sub, "payload.bin", 40 * MB, 3);
        file(&mut t, temp, "empty.tmp", 0, 3);
        let win = dir(&mut t, c, "Windows");
        let wtemp = dir(&mut t, win, "Temp");
        let w = file(&mut t, wtemp, "cab_1.cab", 9 * MB, 10);
        // A folder that merely has the name is left alone.
        let docs = dir(&mut t, alex, "Documents");
        let mine = dir(&mut t, docs, "Temp");
        file(&mut t, mine, "thesis-draft.docx", 3 * MB, 10);
        t.aggregate();

        let s = suggest(&t, ROOT, &Rules::new(NOW));
        assert_eq!(ids(&s, Kind::Temp), vec![sub, w, a]);
        let g = s.group(Kind::Temp);
        assert_eq!((g.count, g.size, g.files), (3, 54 * MB, 3));
        assert!(!s.items().any(|i| i.id == temp || i.id == wtemp));
    }

    #[test]
    fn files_that_live_in_the_cloud_are_never_suggested() {
        let mut t = Tree::new();
        let (_, _, local) = profile(&mut t);
        let temp = dir(&mut t, local, "Temp");
        let here = file(&mut t, temp, "here.tmp", 5 * MB, 2);
        let old = NOW - 90 * DAY;
        t.add(temp, "cloud.tmp", flags::OFFLINE, 5 * MB, 0, old);
        let sub = dir(&mut t, temp, "mixed");
        file(&mut t, sub, "a.tmp", 5 * MB, 90);
        t.add(sub, "b.tmp", flags::OFFLINE, 5 * MB, 0, old);
        t.aggregate();
        let s = suggest(&t, ROOT, &Rules::new(NOW));
        assert_eq!(s.items().map(|i| i.id).collect::<Vec<_>>(), [here]);
    }

    #[test]
    fn caches_only_count_below_appdata() {
        let mut t = Tree::new();
        let (_, alex, local) = profile(&mut t);
        let browser = dir(&mut t, local, "Browser");
        let data = dir(&mut t, browser, "User Data");
        let cache = dir(&mut t, data, "Cache");
        let inner = dir(&mut t, cache, "Cache");
        file(&mut t, inner, "data_1", 200 * MB, 1);
        let gpu = dir(&mut t, data, "gpucache");
        file(&mut t, gpu, "index", 2 * MB, 1);
        let empty = dir(&mut t, data, "Code Cache");
        let photos = dir(&mut t, alex, "Pictures");
        let own = dir(&mut t, photos, "Cache");
        file(&mut t, own, "holiday.jpg", 8 * MB, 1);
        t.aggregate();

        let s = suggest(&t, ROOT, &Rules::new(NOW));
        // The outer cache folder is one entry; nothing inside is listed again.
        assert_eq!(ids(&s, Kind::Cache), vec![cache, gpu]);
        assert_eq!(s.group(Kind::Cache).size, 202 * MB);
        assert!(!s.items().any(|i| i.id == empty || i.id == own));
    }

    #[test]
    fn downloads_are_listed_once_they_are_old() {
        let mut t = Tree::new();
        let (_, alex, _) = profile(&mut t);
        let dl = dir(&mut t, alex, "Downloads");
        let old = file(&mut t, dl, "installer.exe", 80 * MB, 200);
        file(&mut t, dl, "report.pdf", 2 * MB, 5);
        let edge = file(&mut t, dl, "edge.zip", MB, 90);
        file(&mut t, dl, "nearly.zip", MB, 89);
        let unknown = t.add(dl, "undated.bin", 0, 4 * MB, 4 * MB, 0);
        t.aggregate();

        let s = suggest(&t, ROOT, &Rules::new(NOW));
        assert_eq!(ids(&s, Kind::Downloads), vec![old, edge]);
        assert!(!s.items().any(|i| i.id == unknown));
    }

    #[test]
    fn large_old_files_leave_the_system_alone() {
        let mut t = Tree::new();
        let (c, alex, _) = profile(&mut t);
        let vids = dir(&mut t, alex, "Videos");
        let hit = file(&mut t, vids, "wedding.mkv", 900 * MB, 800);
        file(&mut t, vids, "last-week.mkv", 900 * MB, 7);
        file(&mut t, vids, "small.mkv", 99 * MB, 800);
        let cloud = t.add(
            vids,
            "cloud.mov",
            flags::OFFLINE,
            700 * MB,
            0,
            NOW - 800 * DAY,
        );
        let page = t.add(
            c,
            "pagefile.sys",
            flags::SYSTEM | flags::HIDDEN,
            4096 * MB,
            4096 * MB,
            NOW - 900 * DAY,
        );
        let win = dir(&mut t, c, "Windows");
        let sys = file(&mut t, win, "big.dll", 300 * MB, 900);
        let pf = dir(&mut t, c, "Program Files");
        let app = dir(&mut t, pf, "Game");
        let pak = file(&mut t, app, "data.pak", 5000 * MB, 900);
        // An old download is listed as a download, not a second time here.
        let dl = dir(&mut t, alex, "Downloads");
        let iso = file(&mut t, dl, "old.iso", 4000 * MB, 700);
        t.aggregate();

        let s = suggest(&t, ROOT, &Rules::new(NOW));
        assert_eq!(ids(&s, Kind::LargeOld), vec![hit]);
        assert_eq!(ids(&s, Kind::Downloads), vec![iso]);
        for skipped in [cloud, page, sys, pak] {
            assert!(!s.items().any(|i| i.id == skipped));
        }
    }

    #[test]
    fn dumps_anywhere_and_logs_by_size_and_age() {
        let mut t = Tree::new();
        let (c, alex, local) = profile(&mut t);
        let crash = dir(&mut t, local, "CrashDumps");
        let d1 = file(&mut t, crash, "app.exe.1234.dmp", 60 * MB, 3);
        let other = file(&mut t, crash, "notes.txt", MB, 3);
        let docs = dir(&mut t, alex, "Documents");
        let d2 = file(&mut t, docs, "CORE.DMP", 30 * MB, 1);
        let big_log = file(&mut t, docs, "server.log", 50 * MB, 40);
        file(&mut t, docs, "fresh.log", 50 * MB, 2);
        file(&mut t, docs, "tiny.log", MB, 400);
        let win = dir(&mut t, c, "Windows");
        let mem = file(&mut t, win, "MEMORY.DMP", 2000 * MB, 20);
        t.aggregate();

        let s = suggest(&t, ROOT, &Rules::new(NOW));
        assert_eq!(ids(&s, Kind::Dumps), vec![mem, d1, big_log, d2, other]);
    }

    #[test]
    fn a_scan_of_a_subfolder_knows_where_it_is() {
        let mut t = Tree::new();
        let root = t.add_root("C:\\Users\\Alex\\AppData\\Local\\Temp", 0);
        let a = file(&mut t, root, "a.tmp", MB, 1);
        let other = t.add_root("D:\\Temp", 0);
        let b = file(&mut t, other, "b.tmp", 2 * MB, 1);
        let plain = t.add_root("D:\\Work\\Temp", 0);
        file(&mut t, plain, "c.tmp", 2 * MB, 1);
        let profile = t.add_root("c:\\users\\alex", 0);
        let dl = dir(&mut t, profile, "downloads");
        let d = file(&mut t, dl, "old.zip", MB, 300);
        t.aggregate();

        let s = suggest(&t, ROOT, &Rules::new(NOW));
        assert_eq!(ids(&s, Kind::Temp), vec![b, a]);
        assert_eq!(ids(&s, Kind::Downloads), vec![d]);
        // Looking at one scan only.
        let s = suggest(&t, other, &Rules::new(NOW));
        assert_eq!(ids(&s, Kind::Temp), vec![b]);
        assert_eq!(s.group(Kind::Downloads).count, 0);
    }

    #[test]
    fn links_are_never_listed_or_followed() {
        let mut t = Tree::new();
        let (_, _, local) = profile(&mut t);
        let temp = dir(&mut t, local, "Temp");
        let link = t.add(temp, "link", flags::DIR | flags::REPARSE, 0, 0, NOW);
        file(&mut t, link, "target.bin", 500 * MB, 900);
        let real = file(&mut t, temp, "real.tmp", MB, 1);
        t.aggregate();
        let s = suggest(&t, ROOT, &Rules::new(NOW));
        let all: Vec<NodeId> = s.items().map(|i| i.id).collect();
        assert_eq!(all, vec![real]);
    }

    #[test]
    fn the_list_is_capped_but_the_totals_are_not() {
        let mut t = Tree::new();
        let (_, _, local) = profile(&mut t);
        let temp = dir(&mut t, local, "Temp");
        for i in 0..20u64 {
            file(&mut t, temp, &format!("f{i}.tmp"), (i + 1) * MB, 1);
        }
        t.aggregate();
        let rules = Rules {
            max_items: 5,
            ..Rules::new(NOW)
        };
        let s = suggest(&t, ROOT, &rules);
        let g = s.group(Kind::Temp);
        assert_eq!(g.items.len(), 5);
        assert_eq!(g.count, 20);
        assert_eq!(g.size, 210 * MB);
        assert_eq!(g.items[0].size, 20 * MB);
        assert_eq!(s.total(false), 210 * MB);
        assert!(!s.is_empty());
        // No entry appears twice.
        let mut seen: Vec<NodeId> = s.items().map(|i| i.id).collect();
        seen.sort_unstable();
        seen.dedup();
        assert_eq!(seen.len(), 5);
    }

    #[test]
    fn nothing_to_suggest_in_an_ordinary_folder() {
        let mut t = Tree::new();
        let root = t.add_root("D:\\Photos", 0);
        file(&mut t, root, "a.jpg", 5 * MB, 10);
        t.aggregate();
        let s = suggest(&t, ROOT, &Rules::new(NOW));
        assert!(s.is_empty());
        assert_eq!(s.groups.len(), Kind::ALL.len());
        for (i, g) in s.groups.iter().enumerate() {
            assert_eq!(g.kind.index(), i);
        }
    }

    #[test]
    fn csv_lists_every_entry_with_safe_text() {
        let mut t = Tree::new();
        let (_, _, local) = profile(&mut t);
        let temp = dir(&mut t, local, "Temp");
        file(&mut t, temp, "=cmd, \"x\".tmp", MB, 1);
        file(&mut t, temp, "ڕاپۆرت.tmp", 2 * MB, 1);
        t.aggregate();
        let s = suggest(&t, ROOT, &Rules::new(NOW));
        let mut out = Vec::new();
        let rows = write_csv(&t, &s, 0, &mut out).unwrap();
        assert_eq!(rows, 2);
        let text = String::from_utf8(out).unwrap();
        let mut lines = text.trim_start_matches('\u{feff}').split("\r\n");
        assert_eq!(lines.next(), Some(CSV_HEADER));
        let first = lines.next().unwrap();
        assert!(first.starts_with(
            "Temporary files,C:\\Users\\Alex\\AppData\\Local\\Temp\\ڕاپۆرت.tmp,File,2097152,2097152,1,"
        ));
        let second = lines.next().unwrap();
        assert!(second.contains("\"C:\\Users\\Alex\\AppData\\Local\\Temp\\=cmd, \"\"x\"\".tmp\""));
    }
}
