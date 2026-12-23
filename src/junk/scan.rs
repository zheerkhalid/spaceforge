//! Looks for what the rules name. Only reads: nothing in this module can
//! open a file for deleting.

use super::guard::{self, Exclusions};
use super::rules::{Act, Rule, Spot, Take, CHROMIUM_CACHES, FIREFOX_CACHES, RULES};
use super::win::{Entry, Fail, Item};
use super::{note_skip, Base, Options, Places, Progress, Reason, Skip, System};
use crate::scan::ffi::{FILE_ATTRIBUTE_REPARSE_POINT, OFFLINE_MASK};
use crate::util::wildcard_match;
use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::Ordering;

/// Deeper than this is no cache any more, and not worth the risk.
const MAX_DEPTH: usize = 100;

/// One file or folder a scan listed. The nodes of a [`Root`] stand in the
/// order of a walk: what is inside a folder follows it, up to `end`.
#[derive(Clone, Debug)]
pub struct Node {
    pub name: Box<[u16]>,
    pub parent: u32,
    /// Index after the last node inside (own index + 1 for a file).
    pub end: u32,
    pub dir: bool,
    /// A folder that stays, because something in it does.
    pub keep: bool,
    pub size: u64,
    /// Space on the disk.
    pub alloc: u64,
    pub written: u64,
    pub id: u64,
}

pub const NO_PARENT: u32 = u32::MAX;

/// One folder a rule applies to on this PC.
#[derive(Clone, Debug)]
pub struct Root {
    pub base: Base,
    /// The way from the well-known folder to this one.
    pub names: Vec<String>,
    /// Where it is, for people to read.
    pub path: String,
    pub take: Take,
    /// The folder itself must have one of these names.
    pub only: Option<&'static [&'static str]>,
    pub nodes: Vec<Node>,
}

impl Root {
    /// The full path of a node.
    pub fn node_path(&self, mut i: usize) -> String {
        let mut parts = Vec::new();
        loop {
            let n = &self.nodes[i];
            parts.push(String::from_utf16_lossy(&n.name));
            if n.parent == NO_PARENT {
                break;
            }
            i = n.parent as usize;
        }
        parts.reverse();
        format!("{}\\{}", self.path.trim_end_matches('\\'), parts.join("\\"))
    }
}

/// Why a rule that found something cannot be cleaned now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    /// This program is running.
    Running(String),
    /// An update waits for a restart.
    RestartPending,
}

/// A file a program holds open for as long as it uses the folder.
#[derive(Clone, Debug)]
pub struct Lock {
    pub base: Base,
    pub names: Vec<String>,
    pub file: &'static str,
}

/// What a rule found.
#[derive(Clone, Debug)]
pub struct Found {
    pub rule: &'static Rule,
    pub roots: Vec<Root>,
    pub locks: Vec<Lock>,
    pub files: u64,
    /// Empty folders and folders that go with their contents.
    pub folders: u64,
    /// Space on the disk.
    pub bytes: u64,
    pub block: Option<Block>,
    /// Left out by the scan already.
    pub skipped: Vec<Skip>,
    /// Some of it can only be seen with administrator rights.
    pub unseen: bool,
}

impl Found {
    fn new(rule: &'static Rule) -> Found {
        Found {
            rule,
            roots: Vec::new(),
            locks: Vec::new(),
            files: 0,
            folders: 0,
            bytes: 0,
            block: None,
            skipped: Vec::new(),
            unseen: false,
        }
    }

    /// Can be ticked and cleaned right now.
    pub fn ready(&self) -> bool {
        self.rule.cleanable() && self.block.is_none()
    }

    fn worth_showing(&self) -> bool {
        self.files > 0 || self.folders > 0 || self.unseen
    }

    /// The largest files, `(root, node)`, largest first.
    pub fn largest(&self, max: usize) -> Vec<(usize, usize)> {
        let mut all: Vec<(u64, usize, usize)> = self
            .roots
            .iter()
            .enumerate()
            .flat_map(|(r, root)| {
                root.nodes
                    .iter()
                    .enumerate()
                    .filter(|(i, n)| !n.dir || (!n.keep && n.end as usize == i + 1))
                    .map(move |(i, n)| (n.alloc, r, i))
            })
            .collect();
        all.sort_by(|a, b| b.0.cmp(&a.0).then((a.1, a.2).cmp(&(b.1, b.2))));
        all.truncate(max);
        all.into_iter().map(|(_, r, i)| (r, i)).collect()
    }
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub found: Vec<Found>,
    pub stopped: bool,
}

impl Report {
    pub fn get(&self, id: &str) -> Option<&Found> {
        self.found.iter().find(|f| f.rule.id == id)
    }
}

pub(super) fn utf16(name: &str) -> Vec<u16> {
    name.encode_utf16().collect()
}

/// Opens the folder `names` lead to from a well-known folder, step by step
/// and never through a link. `pinned`: nobody may move it while it is open.
/// Also returns the path the folder has to have, for [`guard::check_root`].
pub(super) fn open_root(
    places: &Places,
    base: Base,
    names: &[String],
    pinned: bool,
) -> Result<(Item, String), Fail> {
    let start = places.base(base);
    if !start.is_absolute() {
        return Err(Fail::Gone);
    }
    let mut at = Item::base(&start.to_string_lossy())?;
    let mut expected = at.final_path().ok_or(Fail::Other(0))?;
    for (i, name) in names.iter().enumerate() {
        let wide = utf16(name);
        at = match (i + 1 == names.len(), pinned) {
            (true, true) => at.folder_pinned(&wide)?,
            (true, false) => at.folder(&wide)?,
            _ => at.step(&wide)?,
        };
        if at.info()?.attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(Fail::Other(4390)); // a link: not our folder
        }
        expected = format!("{}\\{name}", expected.trim_end_matches('\\'));
    }
    Ok((at, expected))
}

/// The folders below `base` that `pattern` names; `*` stands for any text
/// within one name. Without a `*` the folder need not exist.
fn expand(base: &Path, pattern: &str) -> Vec<Vec<String>> {
    let mut found: Vec<Vec<String>> = vec![Vec::new()];
    for part in pattern.split('\\').filter(|p| !p.is_empty()) {
        if !part.contains('*') {
            found.iter_mut().for_each(|f| f.push(part.to_string()));
            continue;
        }
        let lower = part.to_lowercase();
        found = found
            .into_iter()
            .flat_map(|f| {
                let dir = base.join(f.join("\\"));
                subfolders(&dir)
                    .into_iter()
                    .filter(|n| wildcard_match(&lower, n))
                    .map(move |n| {
                        let mut f = f.clone();
                        f.push(n);
                        f
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
    }
    found
}

fn subfolders(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        // False for junctions and links.
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// Is this folder in a Chromium data folder a profile?
fn is_profile(dir: &Path, name: &str) -> bool {
    let n = name.to_lowercase();
    matches!(n.as_str(), "default" | "guest profile" | "system profile")
        || n.starts_with("profile ")
        || dir.join(name).join("Preferences").is_file()
}

type Place = (Vec<String>, Take, Option<&'static [&'static str]>);

/// Turns one line of the catalogue into exact folders on this PC.
fn resolve(places: &Places, spot: &Spot) -> (Base, Vec<Place>, Vec<Lock>) {
    let with = |dir: &[String], name: &str| {
        let mut v = dir.to_vec();
        v.push(name.to_string());
        v
    };
    let mut out: Vec<Place> = Vec::new();
    let mut locks = Vec::new();
    match *spot {
        Spot::Folder(base, path, take) => {
            for names in expand(places.base(base), path) {
                out.push((names, take, None));
            }
            (base, out, locks)
        }
        Spot::Chromium(base, path) => {
            for data in expand(places.base(base), path) {
                let dir = places.base(base).join(data.join("\\"));
                let mut homes = vec![data.clone()];
                for name in subfolders(&dir) {
                    if is_profile(&dir, &name) {
                        homes.push(with(&data, &name));
                    }
                }
                for home in homes {
                    for cache in CHROMIUM_CACHES {
                        out.push((with(&home, cache), Take::Contents, Some(&CHROMIUM_CACHES)));
                    }
                }
                locks.push(Lock {
                    base,
                    names: data,
                    file: "lockfile",
                });
            }
            (base, out, locks)
        }
        Spot::Firefox(base, path) => {
            for profiles in expand(places.base(base), path) {
                for name in subfolders(&places.base(base).join(profiles.join("\\"))) {
                    let home = with(&profiles, &name);
                    for cache in FIREFOX_CACHES {
                        out.push((with(&home, cache), Take::Contents, Some(&FIREFOX_CACHES)));
                    }
                    locks.push(Lock {
                        base,
                        names: home,
                        file: "parent.lock",
                    });
                }
            }
            (base, out, locks)
        }
    }
}

/// Is a program of this rule running, or a profile of it in use?
pub(super) fn blocked(
    places: &Places,
    rule: &Rule,
    locks: &[Lock],
    system: &dyn System,
    running: &Option<HashSet<String>>,
) -> Option<Block> {
    if rule.id == "update-downloads" && system.restart_pending() {
        return Some(Block::RestartPending);
    }
    if rule.programs.is_empty() {
        return None;
    }
    let name = || {
        rule.name
            .trim_end_matches(" (built-in browser)")
            .to_string()
    };
    let Some(running) = running else {
        return Some(Block::Running(name()));
    };
    if let Some(p) = rule.programs.iter().find(|p| running.contains(**p)) {
        // Rules that several programs share name the one that is running.
        let own = matches!(
            rule.group,
            super::Group::Browsers | super::Group::Apps if rule.id != "adobe-media"
        );
        return Some(Block::Running(if own { name() } else { p.to_string() }));
    }
    let held = locks.iter().any(|l| {
        open_root(places, l.base, &l.names, false).is_ok_and(|(dir, _)| dir.is_held(l.file))
    });
    held.then(|| Block::Running(name()))
}

/// Checks that hold for every entry, in the scan and again before deleting.
pub(super) fn judge(name: &str, attrs: u32, path: &str, ex: &Exclusions) -> Option<Reason> {
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        Some(Reason::Link)
    } else if attrs & OFFLINE_MASK != 0 {
        Some(Reason::Cloud)
    } else if guard::is_protected_name(name) {
        Some(Reason::Protected)
    } else if ex.covers(path) {
        Some(Reason::Excluded)
    } else {
        None
    }
}

struct Walk<'a> {
    ex: &'a Exclusions,
    cutoff: u64,
    progress: &'a Progress,
    nodes: Vec<Node>,
    skipped: Vec<Skip>,
    unseen: bool,
}

impl Walk<'_> {
    fn push(&mut self, e: &Entry, parent: u32) -> usize {
        let i = self.nodes.len();
        self.nodes.push(Node {
            name: e.name.clone(),
            parent,
            end: i as u32 + 1,
            dir: e.is_dir(),
            keep: false,
            size: e.size,
            alloc: e.alloc,
            written: e.written,
            id: e.id,
        });
        i
    }

    /// Opens a listed subfolder and makes sure it is the listed one.
    /// The time is asked again: listings are sometimes behind for folders.
    fn enter(&self, dir: &Item, e: &Entry) -> Result<(Item, u64), Reason> {
        let sub = dir.folder(&e.name)?;
        let info = sub.info()?;
        if info.attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(Reason::Link);
        }
        if info.id != e.id {
            return Err(Reason::Changed);
        }
        Ok((sub, info.newest))
    }

    fn skip(&mut self, reason: Reason) {
        self.unseen |= reason == Reason::Denied;
        note_skip(&mut self.skipped, reason, 1, 0);
    }

    /// Lists what is in `dir`, each file on its own. Returns whether all of
    /// it was taken. `files`: only files with these names, no folders.
    fn contents(
        &mut self,
        dir: &Item,
        path: &str,
        parent: u32,
        depth: usize,
        files: Option<(&[&str], bool)>,
    ) -> bool {
        let entries = match dir.list() {
            Ok(e) => e,
            Err(f) => {
                self.skip(f.into());
                return false;
            }
        };
        let mut all = true;
        for e in entries {
            if self.progress.stopped() {
                return false;
            }
            let name = String::from_utf16_lossy(&e.name);
            let full = format!("{path}\\{name}");
            if let Some((patterns, deep)) = files {
                let wanted = if e.is_dir() {
                    deep
                } else {
                    patterns
                        .iter()
                        .any(|p| wildcard_match(&p.to_lowercase(), &name))
                };
                if !wanted {
                    all = false;
                    continue;
                }
            }
            let mut problem = judge(&name, e.attrs, &full, self.ex);
            if problem.is_none() && !e.is_dir() && e.newest > self.cutoff {
                problem = Some(Reason::Young);
            }
            if problem.is_none() && e.is_dir() {
                if depth >= MAX_DEPTH {
                    problem = Some(Reason::Refused);
                } else {
                    match self.enter(dir, &e) {
                        Ok((sub, _)) => {
                            let i = self.push(&e, parent);
                            let whole = self.contents(&sub, &full, i as u32, depth + 1, files);
                            self.nodes[i].end = self.nodes.len() as u32;
                            self.nodes[i].keep = !whole || files.is_some();
                            all &= whole;
                            continue;
                        }
                        Err(r) => problem = Some(r),
                    }
                }
            }
            if let Some(reason) = problem {
                self.skip(reason);
                all = false;
                continue;
            }
            self.push(&e, parent);
            self.progress.add(e.alloc);
        }
        all
    }

    /// Lists `e` and everything in it, or says why it has to stay.
    fn whole(
        &mut self,
        dir: &Item,
        e: &Entry,
        path: &str,
        parent: u32,
        depth: usize,
    ) -> Result<(), Reason> {
        if self.progress.stopped() {
            return Err(Reason::Changed);
        }
        let name = String::from_utf16_lossy(&e.name);
        let full = format!("{path}\\{name}");
        if let Some(reason) = judge(&name, e.attrs, &full, self.ex) {
            return Err(reason);
        }
        if e.newest > self.cutoff {
            return Err(Reason::Young);
        }
        if depth >= MAX_DEPTH {
            return Err(Reason::Refused);
        }
        let i = self.push(e, parent);
        if e.is_dir() {
            let (sub, newest) = self.enter(dir, e)?;
            if newest > self.cutoff {
                return Err(Reason::Young);
            }
            for child in sub.list()? {
                self.whole(&sub, &child, &full, i as u32, depth + 1)?;
            }
            self.nodes[i].end = self.nodes.len() as u32;
        }
        Ok(())
    }
}

fn look_into(
    places: &Places,
    found: &mut Found,
    base: Base,
    place: Place,
    opts: &Options,
    progress: &Progress,
) {
    let (names, take, only) = place;
    let (dir, expected) = match open_root(places, base, &names, false) {
        Ok(d) => d,
        Err(Fail::Denied) => {
            found.unseen = true;
            return;
        }
        Err(_) => return,
    };
    let Some(real) = dir.final_path() else { return };
    if guard::check_root(places, &expected, &names, &real, take, only).is_err() {
        return;
    }
    if opts.exclusions.covers(&real) {
        note_skip(&mut found.skipped, Reason::Excluded, 1, 0);
        return;
    }
    let mut walk = Walk {
        ex: &opts.exclusions,
        cutoff: opts.cutoff(found.rule.age),
        progress,
        nodes: Vec::new(),
        skipped: Vec::new(),
        unseen: false,
    };
    let top = real.trim_end_matches('\\').to_string();
    match take {
        Take::Contents => {
            walk.contents(&dir, &top, NO_PARENT, 0, None);
        }
        Take::Files(p) => {
            walk.contents(&dir, &top, NO_PARENT, 0, Some((p, false)));
        }
        Take::FilesBelow(p) => {
            walk.contents(&dir, &top, NO_PARENT, 0, Some((p, true)));
        }
        Take::Whole => match dir.list() {
            Ok(entries) => {
                for e in entries {
                    let mark = walk.nodes.len();
                    match walk.whole(&dir, &e, &top, NO_PARENT, 0) {
                        Ok(()) => {
                            for n in &walk.nodes[mark..] {
                                if !n.dir {
                                    progress.add(n.alloc);
                                }
                            }
                        }
                        Err(reason) => {
                            walk.nodes.truncate(mark);
                            walk.skip(reason);
                        }
                    }
                }
            }
            Err(f) => walk.skip(f.into()),
        },
    }
    found.unseen |= walk.unseen;
    for s in walk.skipped {
        note_skip(&mut found.skipped, s.reason, s.count, s.bytes);
    }
    for n in &walk.nodes {
        if !n.dir {
            found.files += 1;
            found.bytes += n.alloc;
        } else if !n.keep {
            found.folders += 1;
        }
    }
    if !walk.nodes.is_empty() {
        found.roots.push(Root {
            base,
            names,
            path: top,
            take,
            only,
            nodes: walk.nodes,
        });
    }
}

/// Looks for everything the rules know, or only for `ids`. Reads folder
/// listings and nothing else.
pub fn scan(
    places: &Places,
    system: &dyn System,
    opts: &Options,
    ids: Option<&[&str]>,
    progress: &Progress,
) -> Report {
    let running = system.running();
    let mut report = Report::default();
    for (i, rule) in RULES.iter().enumerate() {
        if ids.is_some_and(|ids| !ids.contains(&rule.id)) {
            continue;
        }
        if progress.stopped() {
            report.stopped = true;
            break;
        }
        progress.rule.store(i, Ordering::Relaxed);
        let mut found = Found::new(rule);
        match rule.act {
            Act::EmptyRecycleBin => {
                if let Some((bytes, items)) = system.recycle_bin() {
                    found.bytes = bytes;
                    found.files = items;
                }
            }
            Act::OpenWindowsSettings => {
                for spot in rule.spots {
                    let (base, list, _) = resolve(places, spot);
                    found.unseen |= list
                        .iter()
                        .any(|p| places.base(base).join(p.0.join("\\")).is_dir());
                }
            }
            Act::Delete | Act::ClearDeliveryCache => {
                for spot in rule.spots {
                    let (base, list, locks) = resolve(places, spot);
                    for place in list {
                        look_into(places, &mut found, base, place, opts, progress);
                    }
                    found.locks.extend(locks);
                }
            }
        }
        if found.worth_showing() {
            found.block = blocked(places, rule, &found.locks, system, &running);
            report.found.push(found);
        }
    }
    report.stopped |= progress.stopped();
    report
}
