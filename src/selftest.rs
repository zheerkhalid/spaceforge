//! End-to-end self-test (`--selftest`): generates a folder tree in a temp
//! folder, scans it, and checks every stage against what was written:
//! totals, hard links, links that must not be followed, long paths, delete
//! with live totals, refresh of one folder, snapshot and compare, export,
//! treemap layout. Reports the scan speed. Everything it creates lives in
//! one temp folder that is removed again; nothing else is touched.

use crate::analysis;
use crate::export::{self, ExportOptions, Format};
use crate::scan::{self, Method, Progress, ScanOptions};
use crate::snapshot::{self, Change};
use crate::tree::{flags, NodeId, Tree, ROOT};
use crate::treemap::{self, LayoutOptions, RectF};
use crate::util::{fmt_count, fmt_duration_ms, fmt_size, long_path};
use crate::{drives, sys};
use std::path::{Path, PathBuf};

const BULK_DIRS: usize = 100;
const BULK_FILES: usize = 200;
const BULK_SIZE: usize = 120;

fn check(ok: bool, what: &str) -> Result<(), String> {
    if ok {
        Ok(())
    } else {
        Err(format!("FAILED: {what}"))
    }
}

fn write(path: &Path, len: usize) -> Result<(), String> {
    let long = long_path(&path.to_string_lossy());
    std::fs::write(&long, vec![b'x'; len]).map_err(|e| format!("write {}: {e}", path.display()))
}

fn mkdir(path: &Path) -> Result<(), String> {
    let long = long_path(&path.to_string_lossy());
    std::fs::create_dir_all(&long).map_err(|e| format!("mkdir {}: {e}", path.display()))
}

fn find(tree: &Tree, path: &str) -> Option<NodeId> {
    let mut found = None;
    tree.walk(ROOT, |id, _| {
        if found.is_none() && tree.path(id).eq_ignore_ascii_case(path) {
            found = Some(id);
        }
    });
    found
}

fn scan_walk(path: &str) -> Result<scan::ScanOutput, String> {
    let opts = ScanOptions {
        use_mft: false,
        ..Default::default()
    };
    scan::scan(path, &opts, &Progress::default())
}

struct Cleanup(PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        // The junction first, as a plain directory entry: its target must stay.
        let _ = std::fs::remove_dir(self.0.join("links").join("jump"));
        let _ = std::fs::remove_dir_all(long_path(&self.0.to_string_lossy()));
    }
}

/// A Windows where nothing runs and nothing can be asked for.
struct QuietSystem;

impl crate::junk::System for QuietSystem {
    fn running(&self) -> Option<std::collections::HashSet<String>> {
        Some(Default::default())
    }
    fn restart_pending(&self) -> bool {
        false
    }
    fn recycle_bin(&self) -> Option<(u64, u64)> {
        None
    }
    fn empty_recycle_bin(&self) -> Result<(), String> {
        Err("not in the self-test".into())
    }
    fn clear_delivery_cache(&self) -> Result<(), String> {
        Err("not in the self-test".into())
    }
}

/// The junk cleaner on an invented user below `base`: every rule ticked, and
/// still only the cache and the old temporary file go.
fn junk_stage(base: &Path) -> Result<String, String> {
    use crate::junk::{clean, scan, Options, Places, Progress, RULES};
    let user = base.join("user");
    let places = Places {
        local: user.join("Local"),
        roaming: user.join("Roaming"),
        local_low: user.join("LocalLow"),
        program_data: base.join("junk-programdata"),
        windows: base.join("junk-windows"),
        system_drive: base.join("junk-drive"),
        personal: vec![user.join("Documents")],
        profile: user.clone(),
    };
    let chrome = places.local.join("Google\\Chrome\\User Data\\Default");
    let keep = [
        "History",
        "Cookies",
        "Login Data",
        "Web Data",
        "Preferences",
    ];
    mkdir(&chrome.join("Cache\\Cache_Data"))?;
    mkdir(&places.local.join("Temp"))?;
    for name in keep {
        write(&chrome.join(name), 20_000)?;
    }
    let cache = chrome.join("Cache\\Cache_Data\\f_000001");
    let temp = places.local.join("Temp\\old.tmp");
    write(&cache, 50_000)?;
    write(&temp, 50_000)?;
    // As if it was a month later, so that the temporary file is old.
    let opts = Options::new(crate::util::now_unix() + 30 * 86_400);
    let progress = Progress::default();
    let report = scan(&places, &QuietSystem, &opts, None, &progress);
    let ids: Vec<&str> = RULES.iter().map(|r| r.id).collect();
    let done = clean(&places, &QuietSystem, &report, &ids, &opts, &progress)?;
    check(done.files() == 2, "the junk cleaner deletes two files")?;
    check(
        !cache.exists() && !temp.exists(),
        "the cache and the old temporary file are gone",
    )?;
    for name in keep {
        let ok = std::fs::read(chrome.join(name)).is_ok_and(|b| b == vec![b'x'; 20_000]);
        check(ok, &format!("the browser's {name} file is unchanged"))?;
    }
    Ok(format!(
        "junk cleaner: {} freed on an invented profile, browser data unchanged",
        fmt_size(done.freed())
    ))
}

/// Runs every stage and returns the log lines, or the first failure.
/// `recycle` also sends one generated file to the Recycle Bin (it stays there).
pub fn run_with(recycle: bool) -> Result<Vec<String>, String> {
    let mut log = Vec::new();
    let base = std::env::temp_dir().join(format!("spaceforge-selftest-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    mkdir(&base)?;
    let _cleanup = Cleanup(base.clone());
    let base_str = crate::util::normalize_root(&base.to_string_lossy());

    // ------------------------------------------------------------ 1. generate
    let docs = base.join("docs");
    let media = base.join("media");
    let links = base.join("links");
    for d in [&docs, &media, &links] {
        mkdir(d)?;
    }
    write(&docs.join("a.txt"), 1000)?;
    write(&docs.join("b.bin"), 50_000)?;
    write(&media.join("clip.mp4"), 300_000)?;
    write(&media.join("song.FLAC"), 70_000)?;
    // A path well beyond 260 characters.
    let mut deep = base.join("deep");
    for i in 0..9 {
        deep = deep.join(format!("level-{i}-{}", "n".repeat(30)));
    }
    mkdir(&deep)?;
    write(&deep.join("far-away.txt"), 123)?;
    check(
        deep.to_string_lossy().len() > 300,
        "the deep path is longer than 260 characters",
    )?;
    // A second name for b.bin: must be counted once.
    let hard_ok = std::fs::hard_link(docs.join("b.bin"), links.join("same-as-b.bin")).is_ok();
    // A junction to docs: must be listed, never followed.
    let jump = links.join("jump");
    let junction_ok = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(&jump)
        .arg(&docs)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    for d in 0..BULK_DIRS {
        let dir = base.join("bulk").join(format!("set-{d:03}"));
        mkdir(&dir)?;
        for f in 0..BULK_FILES {
            write(&dir.join(format!("item-{f:03}.dat")), BULK_SIZE)?;
        }
    }
    let bulk_files = (BULK_DIRS * BULK_FILES) as u64;
    let bulk_bytes = bulk_files * BULK_SIZE as u64;
    let unique_files = bulk_files + 5;
    let unique_bytes = bulk_bytes + 1000 + 50_000 + 300_000 + 70_000 + 123;
    // docs, media, links, bulk + sets, deep + 9 levels (+ the junction, a folder entry).
    let dirs = 4 + BULK_DIRS as u64 + 10 + junction_ok as u64;
    log.push(format!(
        "generated {} files in {} folders ({}) under the temp folder",
        fmt_count(unique_files + hard_ok as u64),
        fmt_count(dirs),
        fmt_size(unique_bytes)
    ));

    // ---------------------------------------------------------------- 2. scan
    let out = scan_walk(&base_str)?;
    check(out.method == Method::Walk, "a folder is scanned by walking")?;
    let mut tree = out.tree;
    let root = *tree.roots().first().ok_or("FAILED: the scan has a root")?;
    let r = *tree.node(root);
    check(
        r.files as u64 == unique_files,
        &format!("file count {} = {unique_files}", r.files),
    )?;
    check(
        r.size == unique_bytes,
        &format!("logical size {} = {unique_bytes}", r.size),
    )?;
    check(
        r.dirs as u64 == dirs,
        &format!("folder count {} = {dirs}", r.dirs),
    )?;
    check(r.alloc > 0, "size on disk is reported")?;
    check(out.denied == 0, "no folder was unreadable")?;
    let items = unique_files + dirs;
    let speed = items * 1000 / out.elapsed_ms.max(1);
    log.push(format!(
        "scan (folder walk): {} items in {} = {} items per second; tree memory {} ({} bytes per item)",
        fmt_count(items),
        fmt_duration_ms(out.elapsed_ms),
        fmt_count(speed),
        fmt_size(tree.memory_bytes() as u64),
        tree.memory_bytes() as u64 / items.max(1)
    ));

    if hard_ok {
        let names = ["docs\\b.bin", "links\\same-as-b.bin"];
        let nodes: Vec<NodeId> = names
            .iter()
            .filter_map(|n| find(&tree, &format!("{base_str}\\{n}")))
            .collect();
        check(
            nodes.len() == 2,
            "both names of the hard-linked file are listed",
        )?;
        let linked = nodes
            .iter()
            .filter(|&&n| tree.node(n).has(flags::HARDLINK))
            .count();
        let counted: u64 = nodes.iter().map(|&n| tree.node(n).size).sum();
        check(
            linked == 1 && counted == 50_000,
            "the hard-linked file is counted exactly once",
        )?;
        log.push("hard link: listed twice, counted once".into());
    } else {
        log.push("hard link: could not be created on this volume, skipped".into());
    }
    if junction_ok {
        let j = find(&tree, &format!("{base_str}\\links\\jump"))
            .ok_or("FAILED: the junction is listed")?;
        let n = tree.node(j);
        check(
            n.has(flags::REPARSE)
                && n.is_dir()
                && n.first_child == crate::tree::NONE
                && n.size == 0,
            "the junction is shown as a link and not followed",
        )?;
        log.push("junction: listed as a link, not followed".into());
    } else {
        log.push("junction: could not be created, skipped".into());
    }
    let far = find(&tree, &format!("{}\\far-away.txt", deep.to_string_lossy()))
        .ok_or("FAILED: the file behind the long path is found")?;
    check(tree.node(far).size == 123, "long path file has its size")?;
    log.push(format!(
        "long path: file found {} characters deep",
        tree.path(far).len()
    ));

    // ------------------------------------------------------------ 3. analysis
    let top = analysis::largest_files(&tree, ROOT, 3, false);
    check(
        top.first().map(|&id| tree.name(id)) == Some("clip.mp4"),
        "the largest file is clip.mp4",
    )?;
    let exts = analysis::by_extension(&tree, ROOT, false);
    let dat = exts
        .iter()
        .find(|e| tree.ext_name(e.ext) == "dat")
        .ok_or("FAILED: .dat is in the file types")?;
    check(
        dat.files == bulk_files && dat.size == bulk_bytes,
        "file type totals for .dat",
    )?;
    check(
        exts.iter().any(|e| tree.ext_name(e.ext) == "flac"),
        "extensions are case-insensitive",
    )?;
    let found = analysis::search(
        &tree,
        ROOT,
        &analysis::Filter {
            text: "item-00?.dat".into(),
            ..Default::default()
        },
        analysis::SortBy::Name,
        50,
    );
    check(
        found.matches == BULK_DIRS as u64 * 10,
        &format!("wildcard search finds {} files", BULK_DIRS * 10),
    )?;
    let ages = analysis::age_buckets(&tree, ROOT, crate::util::now_unix());
    check(
        ages.first().map(|b| b.files) == Some(unique_files),
        "all generated files are in the newest age bucket",
    )?;
    log.push(format!(
        "analysis: {} file types, largest files, wildcard search and age buckets agree",
        exts.len()
    ));

    // ------------------------------------------------- 4. snapshot (before)
    let snap = base.join("before.sfsnap");
    let meta = snapshot::save(&tree, &snap, "before", crate::util::now_unix())?;
    check(
        meta.files == unique_files && meta.size == unique_bytes,
        "snapshot header totals",
    )?;
    let (meta2, loaded) = snapshot::load(&snap)?;
    check(meta2 == meta, "snapshot header reads back")?;
    check(
        loaded.node(ROOT).size == unique_bytes
            && loaded.node(ROOT).files as u64 == unique_files
            && loaded.node(ROOT).dirs as u64 == dirs + 1,
        &format!(
            "snapshot round trip keeps the totals ({} bytes, {} files, {} folders; expected {unique_bytes}, {unique_files}, {dirs})",
            loaded.node(ROOT).size,
            loaded.node(ROOT).files,
            loaded.node(ROOT).dirs
        ),
    )?;
    let snap_len = std::fs::metadata(&snap).map(|m| m.len()).unwrap_or(0);
    log.push(format!(
        "snapshot: saved and loaded {} items in {}",
        fmt_count(items),
        fmt_size(snap_len)
    ));
    // The snapshot file itself is not part of the scan; remove it so later rescans agree.
    let _ = std::fs::remove_file(&snap);

    // ------------------------------------------------------------- 5. delete
    let clip = find(&tree, &format!("{base_str}\\media\\clip.mp4"))
        .ok_or("FAILED: clip.mp4 is in the tree")?;
    let clip_path = tree.path(clip);
    check(
        crate::util::normalize_root(&clip_path).starts_with(&base_str),
        "the delete target is inside the temp folder",
    )?;
    sys::delete_permanently(&clip_path)?;
    tree.remove(clip);
    check(
        tree.node(root).size == unique_bytes - 300_000
            && tree.node(root).files as u64 == unique_files - 1,
        "totals shrink right after a delete, without a rescan",
    )?;
    let set0 = find(&tree, &format!("{base_str}\\bulk\\set-000"))
        .ok_or("FAILED: bulk\\set-000 is in the tree")?;
    sys::delete_permanently(&tree.path(set0))?;
    tree.remove(set0);
    let after_bytes = unique_bytes - 300_000 - (BULK_FILES * BULK_SIZE) as u64;
    let after_files = unique_files - 1 - BULK_FILES as u64;
    check(
        tree.node(root).size == after_bytes
            && tree.node(root).files as u64 == after_files
            && tree.node(root).dirs as u64 == dirs - 1,
        "totals shrink after deleting a folder",
    )?;
    let rescan = scan_walk(&base_str)?.tree;
    check(
        rescan.node(ROOT).size == after_bytes && rescan.node(ROOT).files as u64 == after_files,
        "a fresh scan agrees with the updated totals",
    )?;
    check(
        sys::delete_permanently(&base_str[..3]).is_err(),
        "a drive root is refused",
    )?;
    log.push("delete: file and folder removed for good, totals updated without a rescan".into());
    if recycle {
        let victim = docs.join("recycle-me.txt");
        write(&victim, 10)?;
        sys::recycle(&victim.to_string_lossy())?;
        check(
            !victim.exists(),
            "the recycled file is gone from its folder",
        )?;
        log.push("recycle: one generated file was sent to the Recycle Bin".into());
    }

    // ------------------------------------------------------------ 6. refresh
    write(&docs.join("new-report.pdf"), 40_000)?;
    let docs_id = find(&tree, &format!("{base_str}\\docs")).ok_or("FAILED: docs is in the tree")?;
    let fresh = scan_walk(&format!("{base_str}\\docs"))?;
    let new_docs = tree
        .replace(docs_id, &fresh.tree)
        .ok_or("FAILED: the folder is replaced")?;
    check(
        tree.name(new_docs) == "docs" && tree.path(new_docs) == format!("{base_str}\\docs"),
        "the refreshed folder keeps its place and name",
    )?;
    // The refreshed folder was scanned on its own, so b.bin now counts there
    // and its other name outside keeps its earlier state.
    let expect = rescan.node(ROOT).size + 40_000;
    let got = tree.node(root).size;
    check(
        got == expect || got == expect + 50_000,
        &format!("totals after refreshing one folder ({got} vs {expect})"),
    )?;
    log.push("refresh: one folder rescanned and swapped into the tree".into());

    // ------------------------------------------------------------ 7. compare
    let now_tree = scan_walk(&base_str)?.tree;
    let diff = snapshot::compare(&loaded, &now_tree);
    let has = |name: &str, change: Change| {
        diff.nodes
            .iter()
            .any(|n| n.name.eq_ignore_ascii_case(name) && n.change == change)
    };
    check(
        has("clip.mp4", Change::Removed),
        "compare: clip.mp4 is gone",
    )?;
    check(has("set-000", Change::Removed), "compare: set-000 is gone")?;
    check(
        has("new-report.pdf", Change::Added),
        "compare: new-report.pdf is new",
    )?;
    check(has("media", Change::Shrank), "compare: media shrank")?;
    let delta = diff.nodes[0].delta();
    let expect_delta = now_tree.node(ROOT).size as i64 - unique_bytes as i64;
    check(delta == expect_delta, "compare: total difference")?;
    check(
        snapshot::compare(&now_tree, &now_tree)
            .top(10, true, true)
            .is_empty(),
        "compare: identical scans have no changes",
    )?;
    log.push(format!(
        "compare: {} changed entries, total {}",
        diff.nodes.len().saturating_sub(1),
        crate::util::fmt_delta(delta)
    ));

    // ------------------------------------------------------------- 8. export
    let out_dir =
        std::env::temp_dir().join(format!("spaceforge-selftest-out-{}", std::process::id()));
    mkdir(&out_dir)?;
    let _cleanup_out = Cleanup(out_dir.clone());
    let live_items = now_tree.node(ROOT).files as u64 + now_tree.node(ROOT).dirs as u64;
    for format in [Format::Csv, Format::Json, Format::Html] {
        let path = out_dir.join(format!("report.{}", format.extension()));
        let rows = export::export(
            &now_tree,
            ROOT,
            &path,
            &ExportOptions {
                format,
                ..Default::default()
            },
        )?;
        let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
        check(rows > 0 && !text.is_empty(), "export wrote something")?;
        match format {
            Format::Csv => {
                check(
                    text.lines().count() as u64 == rows + 1,
                    "CSV has one line per entry plus the header",
                )?;
                check(rows >= live_items, "CSV lists every file and folder")?;
                check(text.contains("new-report.pdf"), "CSV names the files")?;
            }
            Format::Json => {
                let v: serde_json::Value =
                    serde_json::from_str(&text).map_err(|e| format!("FAILED: JSON parses: {e}"))?;
                check(v.get("root").is_some(), "JSON has a root")?;
            }
            Format::Html => {
                check(
                    text.contains("</html>") && !text.to_lowercase().contains("<script"),
                    "HTML is complete and script-free",
                )?;
            }
        }
    }
    log.push("export: CSV, JSON and HTML written and checked".into());

    // ------------------------------------------------------------ 9. treemap
    let rect = RectF::new(0.0, 0.0, 1200.0, 700.0);
    let t0 = std::time::Instant::now();
    let tiles = treemap::layout(&now_tree, ROOT, rect, &LayoutOptions::default());
    let ms = t0.elapsed().as_micros() as f64 / 1000.0;
    check(!tiles.is_empty(), "the treemap has tiles")?;
    check(
        tiles.iter().all(|t| {
            t.rect.x >= -0.01
                && t.rect.y >= -0.01
                && t.rect.x + t.rect.w <= 1200.01
                && t.rect.y + t.rect.h <= 700.01
        }),
        "every treemap tile lies inside the drawing area",
    )?;
    log.push(format!(
        "treemap: {} tiles laid out in {ms:.1} ms",
        fmt_count(tiles.len() as u64)
    ));

    // ----------------------------------------------------------- 10. drives
    let ds = drives::list();
    check(!ds.is_empty(), "at least one drive is listed")?;
    let here = drives::for_path(&base_str).ok_or("FAILED: the temp folder's drive is known")?;
    log.push(format!(
        "drives: {} found; the temp folder is on a {} volume",
        ds.len(),
        here.fs
    ));

    // ------------------------------------------------------ 11. MFT fast scan
    if !sys::is_elevated() {
        log.push(
            "fast scan (MFT): skipped, this run has no administrator rights. Run the self-test from an elevated prompt to measure it."
                .into(),
        );
    } else if !here.fs.eq_ignore_ascii_case("NTFS") {
        log.push(format!(
            "fast scan (MFT): skipped, the temp folder is on a {} volume",
            here.fs
        ));
    } else {
        // Read-only: the master file table of the volume is read and parsed.
        let out = scan::scan(&here.root, &ScanOptions::default(), &Progress::default())?;
        let n = *out.tree.node(ROOT);
        let items = n.files as u64 + n.dirs as u64;
        check(
            out.method == Method::Mft,
            &format!("the drive is read through the MFT ({})", out.note),
        )?;
        check(items > 1000, "the fast scan finds the drive's files")?;
        let used = here.used();
        let ratio = n.alloc as f64 / used.max(1) as f64;
        check(
            (0.5..=1.2).contains(&ratio),
            &format!(
                "fast scan total on disk ({}) is close to the used space ({})",
                fmt_size(n.alloc),
                fmt_size(used)
            ),
        )?;
        // The generated tree must be in there with the right totals.
        let mine =
            find(&out.tree, &base_str).ok_or("FAILED: the fast scan sees the temp folder")?;
        check(
            out.tree.node(mine).size == now_tree.node(ROOT).size
                && out.tree.node(mine).files == now_tree.node(ROOT).files,
            "fast scan and folder walk agree on the generated tree",
        )?;
        log.push(format!(
            "fast scan (MFT) of {}: {} items in {} = {} items per second; {} of {} used accounted for; tree memory {}",
            here.root,
            fmt_count(items),
            fmt_duration_ms(out.elapsed_ms),
            fmt_count(items * 1000 / out.elapsed_ms.max(1)),
            fmt_size(n.alloc),
            fmt_size(used),
            fmt_size(out.tree.memory_bytes() as u64)
        ));
    }

    log.push(junk_stage(&base)?);

    drop(_cleanup_out);
    drop(_cleanup);
    check(!base.exists(), "the temp folder was removed")?;
    log.push("cleanup: temp folders removed".into());
    Ok(log)
}

pub fn run() -> Result<Vec<String>, String> {
    run_with(false)
}
