//! Deletes what a scan listed, and nothing else.
//!
//! Every item is looked at again through its own handle right before it goes.
//! What is different from the scan, in use, protected, excluded or a link
//! stays, and is counted. Deleting is for good: moving junk to the Recycle
//! Bin would free nothing.

use super::guard;
use super::rules::{Act, Spot, Take};
use super::scan::{self, blocked, judge, open_root, Block, Found, Node, Report, Root};
use super::win::{Fail, Item};
use super::{
    note_skip, Exclusions, Options, Outcome, Places, Progress, Reason, RuleOutcome, System, RULES,
};
use crate::sys;
use std::sync::atomic::Ordering;

/// Paths kept per rule to show what was skipped.
const SAMPLES: usize = 100;

struct Cleaner<'a> {
    ex: &'a Exclusions,
    cutoff: u64,
    /// Entries go as a whole, so an unknown one in a folder matters.
    whole: bool,
    progress: &'a Progress,
    out: RuleOutcome,
}

/// The entries directly inside `from..to`.
fn children(nodes: &[Node], from: usize, to: usize) -> impl Iterator<Item = usize> + '_ {
    let mut next = from;
    std::iter::from_fn(move || {
        (next < to).then(|| {
            let i = next;
            next = (nodes[i].end as usize).max(i + 1);
            i
        })
    })
}

fn bytes_in(nodes: &[Node], i: usize) -> u64 {
    nodes[i..(nodes[i].end as usize).max(i + 1)]
        .iter()
        .filter(|n| !n.dir)
        .map(|n| n.alloc)
        .sum()
}

impl Cleaner<'_> {
    fn skip(&mut self, reason: Reason, count: u64, bytes: u64, path: &str) {
        note_skip(&mut self.out.skipped, reason, count, bytes);
        if self.out.samples.len() < SAMPLES {
            self.out.samples.push((reason, path.to_string()));
        }
    }

    /// Opens the file for deleting if it still is what the scan saw.
    /// `None`: it is gone already.
    fn open_file(&self, dir: &Item, n: &Node, path: &str) -> Result<Option<(Item, u64)>, Reason> {
        let file = match dir.file_to_delete(&n.name) {
            Ok(f) => f,
            Err(Fail::Gone) => return Ok(None),
            Err(f) => return Err(f.into()),
        };
        let info = file.info()?;
        let name = String::from_utf16_lossy(&n.name);
        if let Some(reason) = judge(&name, info.attrs, path, self.ex) {
            return Err(reason);
        }
        if info.id != n.id || info.size != n.size || info.written != n.written {
            return Err(Reason::Changed);
        }
        if info.newest > self.cutoff {
            return Err(Reason::Young);
        }
        // The data stays as long as it has another name somewhere.
        let freed = if info.links > 1 { 0 } else { info.alloc };
        Ok(Some((file, freed)))
    }

    /// Opens a listed folder if it still is the same one.
    fn open_folder(
        &self,
        dir: &Item,
        n: &Node,
        path: &str,
        delete: bool,
    ) -> Result<Option<Item>, Reason> {
        let open = if delete {
            dir.folder_to_delete(&n.name)
        } else {
            dir.folder_pinned(&n.name)
        };
        let sub = match open {
            Ok(s) => s,
            Err(Fail::Gone) => return Ok(None),
            Err(f) => return Err(f.into()),
        };
        let info = sub.info()?;
        let name = String::from_utf16_lossy(&n.name);
        if let Some(reason) = judge(&name, info.attrs, path, self.ex) {
            return Err(reason);
        }
        if info.id != n.id {
            return Err(Reason::Changed);
        }
        Ok(Some(sub))
    }

    /// Would all of entry `i` go? Tried on every file before the first is deleted.
    fn probe(&self, dir: &Item, nodes: &[Node], i: usize, path: &str) -> Result<(), Reason> {
        let n = &nodes[i];
        if !n.dir {
            return self.open_file(dir, n, path).map(|_| ());
        }
        let Some(sub) = self.open_folder(dir, n, path, true)? else {
            return Ok(());
        };
        let known: Vec<usize> = children(nodes, i + 1, n.end as usize).collect();
        if sub.list()?.len() > known.len() {
            return Err(Reason::Changed); // somebody put something in
        }
        for c in known {
            let full = format!("{path}\\{}", String::from_utf16_lossy(&nodes[c].name));
            self.probe(&sub, nodes, c, &full)?;
        }
        Ok(())
    }

    /// Deletes entry `i` and what the scan listed in it. Returns whether the
    /// folder it was in may go as well, as far as this entry is concerned.
    fn remove(&mut self, dir: &Item, nodes: &[Node], i: usize, path: &str) -> bool {
        if self.progress.stopped() {
            return false;
        }
        let n = &nodes[i];
        if !n.dir {
            let result = match self.open_file(dir, n, path) {
                Ok(None) => return true,
                Ok(Some((file, freed))) => match file.delete() {
                    Ok(()) => {
                        self.out.files += 1;
                        self.out.freed += freed;
                        self.progress.add(freed);
                        return true;
                    }
                    // We had it to ourselves: a program has it loaded.
                    Err(Fail::Denied) => Reason::InUse,
                    Err(f) => f.into(),
                },
                Err(reason) => reason,
            };
            self.skip(result, 1, n.alloc, path);
            return false;
        }
        let sub = match self.open_folder(dir, n, path, !n.keep) {
            Ok(Some(s)) => s,
            Ok(None) => return true,
            Err(reason) => {
                let inside = &nodes[i + 1..n.end as usize];
                let count = inside.iter().filter(|n| !n.dir).count() as u64;
                self.skip(reason, count.max(1), bytes_in(nodes, i), path);
                return false;
            }
        };
        let mut empty = !n.keep;
        for c in children(nodes, i + 1, n.end as usize) {
            let full = format!("{path}\\{}", String::from_utf16_lossy(&nodes[c].name));
            empty &= self.remove(&sub, nodes, c, &full);
        }
        // Not empty after all: something new came in. Then it stays.
        empty && sub.delete().is_ok()
    }

    fn root(&mut self, places: &Places, root: &Root) {
        let all: u64 = root.nodes.iter().filter(|n| !n.dir).map(|n| n.alloc).sum();
        let files = root.nodes.iter().filter(|n| !n.dir).count() as u64;
        let (dir, expected) = match open_root(places, root.base, &root.names, true) {
            Ok(d) => d,
            Err(Fail::Gone) => return,
            Err(f) => {
                let reason = match f {
                    Fail::Other(_) => Reason::Refused,
                    f => f.into(),
                };
                self.skip(reason, files.max(1), all, &root.path);
                return;
            }
        };
        let real = dir.final_path().unwrap_or_default();
        let fine = guard::check_root(places, &expected, &root.names, &real, root.take, root.only);
        if fine.is_err() {
            self.skip(Reason::Refused, files.max(1), all, &root.path);
            return;
        }
        let top = real.trim_end_matches('\\');
        if self.ex.covers(&real) {
            self.skip(Reason::Excluded, files.max(1), all, top);
            return;
        }
        let nodes = &root.nodes;
        for i in children(nodes, 0, nodes.len()) {
            if self.progress.stopped() {
                return;
            }
            let path = format!("{top}\\{}", String::from_utf16_lossy(&nodes[i].name));
            if self.whole {
                if let Err(reason) = self.probe(&dir, nodes, i, &path) {
                    self.skip(reason, 1, bytes_in(nodes, i), &path);
                    continue;
                }
            }
            self.remove(&dir, nodes, i, &path);
        }
    }
}

fn clean_rule(
    places: &Places,
    system: &dyn System,
    found: &Found,
    opts: &Options,
    progress: &Progress,
) -> RuleOutcome {
    let rule = found.rule;
    let mut out = RuleOutcome {
        id: rule.id.to_string(),
        ..Default::default()
    };
    // Asked again: a program may have been started since the scan.
    match blocked(places, rule, &found.locks, system, &system.running()) {
        Some(Block::Running(name)) => {
            note_skip(
                &mut out.skipped,
                Reason::Running,
                found.files.max(1),
                found.bytes,
            );
            out.note = Some(format!("{name} is running."));
            return out;
        }
        Some(Block::RestartPending) => {
            note_skip(
                &mut out.skipped,
                Reason::InUse,
                found.files.max(1),
                found.bytes,
            );
            out.note = Some("An update waits for a restart of Windows.".into());
            return out;
        }
        None => {}
    }
    match rule.act {
        Act::OpenWindowsSettings => {}
        Act::EmptyRecycleBin => {
            let before = system.recycle_bin().unwrap_or((0, 0));
            out.note = system.empty_recycle_bin().err();
            let after = system.recycle_bin().unwrap_or(before);
            out.freed = before.0.saturating_sub(after.0);
            out.files = before.1.saturating_sub(after.1);
            progress.bytes.fetch_add(out.freed, Ordering::Relaxed);
        }
        Act::ClearDeliveryCache => {
            // Windows does it; what it freed is measured before and after.
            let measure = || {
                let quiet = Progress::default();
                let ids = [rule.id];
                let r = scan::scan(places, system, opts, Some(&ids), &quiet);
                r.found.first().map_or((0, 0), |f| (f.bytes, f.files))
            };
            debug_assert!(matches!(rule.spots, [Spot::Folder(..)]));
            let before = measure();
            out.note = system.clear_delivery_cache().err();
            let after = measure();
            out.freed = before.0.saturating_sub(after.0);
            out.files = before.1.saturating_sub(after.1);
            progress.bytes.fetch_add(out.freed, Ordering::Relaxed);
        }
        Act::Delete => {
            let mut cleaner = Cleaner {
                ex: &opts.exclusions,
                cutoff: opts.cutoff(rule.age),
                whole: false,
                progress,
                out,
            };
            for root in &found.roots {
                cleaner.whole = root.take == Take::Whole;
                cleaner.root(places, root);
            }
            out = cleaner.out;
        }
    }
    out
}

/// Cleans the rules in `ids`, as `report` listed them.
pub fn clean(
    places: &Places,
    system: &dyn System,
    report: &Report,
    ids: &[&str],
    opts: &Options,
    progress: &Progress,
) -> Result<Outcome, String> {
    sys::guard_write()?;
    let mut outcome = Outcome::default();
    for found in &report.found {
        if !ids.contains(&found.rule.id) || !found.rule.cleanable() {
            continue;
        }
        if progress.stopped() {
            break;
        }
        if let Some(i) = RULES.iter().position(|r| r.id == found.rule.id) {
            progress.rule.store(i, Ordering::Relaxed);
        }
        outcome
            .rules
            .push(clean_rule(places, system, found, opts, progress));
    }
    outcome.stopped = progress.stopped();
    Ok(outcome)
}
